use super::bird_ledger::{
    apply_bird_movement, lock_batch_row, reverse_source_movement, BirdLedgerError,
    BirdMovementInput, BirdMovementKind, ReversalOutcome,
};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use chrono::{Duration, NaiveDate, Utc};
use entity::{
    batch_requirements, batches, bird_count_history,
    sea_orm_active_enums::{BatchStatus, RequirementStatus},
};
use rust_decimal::Decimal;
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend, DbErr,
    EntityTrait, Set, Statement, TransactionTrait, Value,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use std::collections::HashSet;

#[cfg(test)]
#[path = "visits_tests.rs"]
mod tests;

#[derive(Debug)]
pub struct Error(StatusCode, String);
type Result<T> = std::result::Result<T, Error>;

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}

fn conflict(message: &str) -> Error {
    Error(StatusCode::CONFLICT, message.into())
}

impl From<DbErr> for Error {
    fn from(e: DbErr) -> Self {
        tracing::error!(error = %e, "Visit query failed");
        Error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not process visit data.".into(),
        )
    }
}

impl From<BirdLedgerError> for Error {
    fn from(e: BirdLedgerError) -> Self {
        match e {
            BirdLedgerError::Db(msg) => DbErr::Custom(msg).into(),
            _ => conflict(&e.to_string()),
        }
    }
}

fn sql(text: &str, args: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, text, args)
}

async fn snapshot(db: &impl ConnectionTrait, id: Option<i32>) -> Result<Json<JsonValue>> {
    let row = db
        .query_one(sql(include_str!("visits.sql"), vec![id.into()]))
        .await?
        .ok_or_else(|| conflict("No register data."))?;
    let data: JsonValue = row.try_get("", "data")?;
    if id.is_some() && data["batches"][0].is_null() {
        return Err(Error(StatusCode::NOT_FOUND, "Batch not found.".into()));
    }
    Ok(Json(data))
}

pub async fn list(State(db): State<DatabaseConnection>) -> Result<Json<JsonValue>> {
    snapshot(&db, None).await
}

pub async fn detail(
    State(db): State<DatabaseConnection>,
    Path(id): Path<i32>,
) -> Result<Json<JsonValue>> {
    snapshot(&db, Some(id)).await
}

#[derive(Deserialize, Serialize, Debug)]
struct Observation {
    day: i32,
    version: i32,
    legacy: i32,
    deaths: i32,
    feed: Decimal,
    weight: Option<i32>,
    notes: String,
}

#[derive(Deserialize)]
pub struct Visit {
    request_id: String,
    start: NaiveDate,
    entries: Vec<Observation>,
}

#[derive(Deserialize)]
pub struct Delivery {
    request_id: String,
    start: NaiveDate,
    day: i32,
    code: String,
    kg: Decimal,
}

fn check_request(batch: &batches::Model, start: NaiveDate, key: &str) -> Result<()> {
    if !matches!(batch.status, Some(BatchStatus::Open | BatchStatus::Live))
        || start != batch.start_date
    {
        return Err(conflict("Batch changed or closed. Refresh the register."));
    }
    uuid::Uuid::parse_str(key).map_err(|_| conflict("Invalid request ID."))?;
    Ok(())
}

fn record_date(start: NaiveDate, day: i32) -> Result<NaiveDate> {
    let today = (Utc::now() + Duration::minutes(330)).date_naive();
    if day < 1 || i64::from(day) > (today - start).num_days() + 1 {
        return Err(conflict("Date outside the batch period."));
    }
    Ok(start + Duration::days(i64::from(day - 1)))
}

fn actor(sub: &str) -> Result<i32> {
    sub.parse()
        .map_err(|_| Error(StatusCode::UNAUTHORIZED, "Sign in again.".into()))
}

pub async fn save(
    State(db): State<DatabaseConnection>,
    Path(id): Path<i32>,
    Extension(sub): Extension<String>,
    Json(visit): Json<Visit>,
) -> Result<Json<JsonValue>> {
    let tx = db.begin().await?;
    save_in_tx(&tx, id, actor(&sub)?, visit).await?;
    tx.commit().await?;
    Ok(Json(json!({"saved":true})))
}

async fn save_in_tx(tx: &DatabaseTransaction, id: i32, user: i32, visit: Visit) -> Result<()> {
    let b = lock_batch_row(tx, id).await?;
    check_request(&b, visit.start, &visit.request_id)?;
    let mut seen = HashSet::new();
    if visit.entries.is_empty()
        || visit.entries.iter().any(|e| {
            !seen.insert(e.day)
                || e.deaths < 0
                || e.feed < Decimal::ZERO
                || e.feed >= Decimal::from(100_000_000)
                || e.feed.normalize().scale() > 2
                || e.weight.is_some_and(|v| v <= 0)
                || e.notes.chars().count() > 2000
        })
    {
        return Err(conflict(
            "Check visit dates, mortality, feed, weight and remarks.",
        ));
    }
    let key = visit.request_id;
    let args = vec![
        key.clone().into(),
        id.into(),
        user.into(),
        json!(visit.entries).into(),
    ];
    let inserted = tx
        .execute(sql(
            "INSERT INTO batch_visits(request_id,batch_id,actor_id,observations)
         VALUES ($1::text::uuid,$2,$3,$4) ON CONFLICT DO NOTHING",
            args.clone(),
        ))
        .await?;
    if inserted.rows_affected() == 0 {
        tx.query_one(sql(
            "SELECT 1 FROM batch_visits WHERE request_id=$1::text::uuid
            AND batch_id=$2 AND actor_id=$3 AND observations=$4",
            args,
        ))
        .await?
        .ok_or_else(|| conflict("Request ID already used."))?;
        return Ok(());
    }
    // Reverse edited mortality first, so moving a death between dates never needs extra birds.
    let mut records = Vec::new();
    for e in visit.entries {
        let date = record_date(b.start_date, e.day)?;
        let old = tx.query_one(sql(
            "SELECT d.version,d.mortality_id,coalesce(h.deaths,0) AS deaths,
             (SELECT coalesce(sum(x.deaths),0)::int FROM bird_count_history x
              WHERE x.batch_id=$1 AND x.record_date=$2 AND x.record_id IS DISTINCT FROM d.mortality_id) AS legacy
             FROM (SELECT 1) seed LEFT JOIN batch_daily_records d ON d.batch_id=$1 AND d.record_date=$2
             LEFT JOIN bird_count_history h ON h.record_id=d.mortality_id",vec![id.into(), date.into()])).await?
             .ok_or_else(|| conflict("Missing record."))?;
        let version: Option<i32> = old.try_get("", "version")?;
        let legacy: i32 = old.try_get("", "legacy")?;
        if e.version != version.unwrap_or(0) || legacy != e.legacy {
            return Err(conflict(
                "This date was updated elsewhere. Reopen the visit to review it.",
            ));
        }
        if e.deaths < legacy {
            return Err(conflict(
                "Mortality cannot be less than the existing office record.",
            ));
        }
        let deaths = e.deaths - legacy;
        let previous: i32 = old.try_get("", "deaths")?;
        let mut source: Option<i32> = old.try_get("", "mortality_id")?;
        if deaths != previous {
            super::bird_ledger::require_reconciled(&b)?;
            if let Some(record) = source.take() {
                if matches!(
                    reverse_source_movement(
                        tx,
                        id,
                        "bird_count_history",
                        record,
                        Some(user),
                        date,
                        format!("Visit correction {key}")
                    )
                    .await?,
                    ReversalOutcome::NotLedgered
                ) {
                    return Err(conflict("Missing mortality movement. Contact the office."));
                }
                tx.execute(sql(
                    "UPDATE batch_daily_records SET mortality_id=NULL WHERE mortality_id=$1",
                    vec![record.into()],
                ))
                .await?;
                bird_count_history::Entity::delete_by_id(record)
                    .exec(tx)
                    .await?;
            }
        }
        records.push((date, e, deaths, source));
    }
    for (date, e, deaths, mut source) in records {
        if deaths > 0 && source.is_none() {
            let notes = format!("Visit {key}: {deaths} deaths");
            let record = bird_count_history::ActiveModel {
                batch_id: Set(id),
                record_date: Set(date),
                deaths: Set(deaths),
                additions: Set(0),
                notes: Set(notes.clone()),
                created_at: Set(Utc::now().into()),
                ..Default::default()
            }
            .insert(tx)
            .await?;
            apply_bird_movement(
                tx,
                BirdMovementInput {
                    batch_id: id,
                    kind: BirdMovementKind::Mortality,
                    delta: -deaths,
                    movement_date: date,
                    actor_id: Some(user),
                    source_table: "bird_count_history",
                    source_id: record.record_id,
                    reverses_movement_id: None,
                    notes,
                },
            )
            .await?;
            source = Some(record.record_id);
        }
        tx.execute(sql(
            "INSERT INTO batch_daily_records(batch_id,record_date,visit_id,feed_kg,weight_g,notes,mortality_id)
             VALUES ($1,$2,$3::text::uuid,$4,$5,$6,$7)
             ON CONFLICT (batch_id,record_date) DO UPDATE SET version=batch_daily_records.version+1,
             visit_id=excluded.visit_id,feed_kg=excluded.feed_kg,weight_g=excluded.weight_g,
             notes=excluded.notes,mortality_id=excluded.mortality_id",
            vec![id.into(),date.into(),key.clone().into(),e.feed.into(),e.weight.into(),e.notes.into(),source.into()]
        )).await?;
    }
    Ok(())
}

pub async fn request_feed(
    State(db): State<DatabaseConnection>,
    Path(id): Path<i32>,
    Extension(sub): Extension<String>,
    Json(input): Json<Delivery>,
) -> Result<Json<JsonValue>> {
    let tx = db.begin().await?;
    delivery_in_tx(&tx, id, actor(&sub)?, input).await?;
    tx.commit().await?;
    Ok(Json(json!({"saved":true})))
}

async fn delivery_in_tx(
    tx: &DatabaseTransaction,
    id: i32,
    user: i32,
    input: Delivery,
) -> Result<()> {
    let b = lock_batch_row(tx, id).await?;
    check_request(&b, input.start, &input.request_id)?;
    let date = record_date(b.start_date, input.day)?;
    let item = tx
        .query_one(sql(
            "SELECT lower(unit) AS unit FROM items
        WHERE item_code=$1 AND item_category='feed' AND upper(item_name)<>'FEED DELIVERY'",
            vec![input.code.clone().into()],
        ))
        .await?
        .ok_or_else(|| conflict("Select a feed item."))?;
    let unit: String = item.try_get("", "unit")?;
    let factor = match unit.as_str() {
        "bags" => 50,
        "kg" | "kgs" => 1,
        _ => return Err(conflict("Unsupported feed unit.")),
    };
    let quantity = input.kg / Decimal::from(factor);
    if input.kg <= Decimal::ZERO
        || input.kg >= Decimal::from(100_000_000)
        || quantity.normalize().scale() > 2
    {
        return Err(conflict(
            "Enter a positive quantity compatible with inventory precision (0.5 kg for bags).",
        ));
    }
    if tx.query_one(sql("SELECT 1 FROM visit_feed_requests v JOIN batch_requirements r USING(requirement_id)
        WHERE request_id=$1::text::uuid AND r.batch_id=$2 AND r.supervisor_id=$3 AND v.delivery_date=$4
        AND r.item_code=$5 AND r.quantity=$6",vec![input.request_id.clone().into(),id.into(),user.into(),
        date.into(),input.code.clone().into(),quantity.into()])).await?.is_some() {return Ok(())}
    let request = batch_requirements::ActiveModel {
        batch_id: Set(id),
        line_id: Set(b.line_id),
        supervisor_id: Set(user),
        item_code: Set(input.code),
        quantity: Set(quantity),
        request_date: Set(date),
        status: Set(RequirementStatus::Pending),
        ..Default::default()
    }
    .insert(tx)
    .await?;
    tx.execute(sql(
        "INSERT INTO visit_feed_requests(request_id,requirement_id,delivery_date)
        VALUES ($1::text::uuid,$2,$3)",
        vec![
            input.request_id.into(),
            request.requirement_id.into(),
            date.into(),
        ],
    ))
    .await?;
    Ok(())
}
