use axum::extract::{Extension, Path, State};
use chrono::Utc;
use entity::bird_count_history;
use reqwest::StatusCode;
use sea_orm::{
    ActiveModelTrait, ConnectionTrait, DatabaseConnection, DbBackend, EntityTrait, Set, Statement,
    TransactionTrait,
};

use crate::handlers::bird_ledger::{
    apply_bird_movement, lock_reconciled_batch, reverse_if_ledgered, BirdLedgerError,
    BirdMovementInput, BirdMovementKind,
};
use crate::handlers::purchases::internal_error;

pub async fn create_bird_count_history(
    State(db): State<DatabaseConnection>,
    Extension(sub): Extension<String>,
    axum::Json(payload): axum::Json<crate::models::CreateBirdCountHistory>,
) -> Result<axum::Json<bird_count_history::Model>, StatusCode> {
    if payload.additions < 0 || payload.deaths < 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    if payload.additions == 0 && payload.deaths == 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let actor_id = sub.parse::<i32>().map_err(|_| StatusCode::UNAUTHORIZED)?;

    let txn = db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // Lock + reconciliation gate before any write for this batch.
    lock_reconciled_batch(&txn, payload.batch_id)
        .await
        .map_err(|e| match e {
            BirdLedgerError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
            _ => StatusCode::BAD_REQUEST,
        })?;

    // Visits owns mortality on recorded dates. Keep the office additions path.
    if payload.deaths > 0
        && txn.get_database_backend() == DbBackend::Postgres
        && txn
            .query_one(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT 1 FROM batch_daily_records WHERE batch_id=$1 AND record_date=$2",
                [payload.batch_id.into(), payload.record_date.into()],
            ))
            .await
            .map_err(internal_error("check visit date"))?
            .is_some()
    {
        return Err(StatusCode::CONFLICT);
    }
    // Insert the log row first so the ledger movements can point at it.
    let new_record = bird_count_history::ActiveModel {
        batch_id: Set(payload.batch_id),
        record_date: Set(payload.record_date),
        deaths: Set(payload.deaths),
        additions: Set(payload.additions),
        notes: Set(payload.notes.clone().unwrap_or_else(|| {
            match (payload.additions, payload.deaths) {
                (add, dead) if add > 0 && dead > 0 => format!(
                    "{} birds added and {} birds died on {}",
                    add, dead, payload.record_date
                ),
                (add, _) if add > 0 => {
                    format!("{} birds added on {}", add, payload.record_date)
                }
                (_, dead) => format!("{} birds died on {}", dead, payload.record_date),
            }
        })),
        created_at: Set(Utc::now().into()),
        ..Default::default()
    };

    let record = new_record
        .insert(&txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // Preserve additions and deaths as separate signed movements, including
    // equal values (net zero). Never silently net them into one mislabeled row.
    let mut applied: Vec<(BirdMovementKind, i32)> = Vec::new();
    if payload.additions > 0 {
        applied.push((BirdMovementKind::Addition, payload.additions));
    }
    if payload.deaths > 0 {
        applied.push((BirdMovementKind::Mortality, -payload.deaths));
    }

    for (kind, delta) in &applied {
        if let Err(e) = apply_bird_movement(
            &txn,
            BirdMovementInput {
                batch_id: payload.batch_id,
                kind: kind.clone(),
                delta: *delta,
                movement_date: payload.record_date,
                actor_id: Some(actor_id),
                source_table: "bird_count_history",
                source_id: record.record_id,
                reverses_movement_id: None,
                notes: record.notes.clone(),
            },
        )
        .await
        {
            let _ = txn.rollback().await;
            return Err(match e {
                BirdLedgerError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
                _ => StatusCode::BAD_REQUEST,
            });
        }
    }

    txn.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(axum::Json(record))
}

pub async fn delete_bird_count_history(
    State(db): State<DatabaseConnection>,
    Path(record_id): Path<i32>,
    Extension(sub): Extension<String>,
) -> Result<reqwest::StatusCode, reqwest::StatusCode> {
    let actor_id = sub
        .parse::<i32>()
        .map_err(|_| reqwest::StatusCode::UNAUTHORIZED)?;
    let txn = db
        .begin()
        .await
        .map_err(internal_error("begin transaction"))?;

    // Fetch record to find the batch, then lock the batch before the child row.
    let record = bird_count_history::Entity::find_by_id(record_id)
        .one(&txn)
        .await
        .map_err(internal_error("fetch bird_count_history"))?
        .ok_or(reqwest::StatusCode::NOT_FOUND)?;
    let batch_id = record.batch_id;

    if let Err(e) = lock_reconciled_batch(&txn, batch_id).await {
        let _ = txn.rollback().await;
        return Err(match e {
            BirdLedgerError::Db(_) => reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            _ => reqwest::StatusCode::BAD_REQUEST,
        });
    }

    // Re-fetch after locking the batch so two deletes cannot both reverse.
    let _record = bird_count_history::Entity::find_by_id(record_id)
        .one(&txn)
        .await
        .map_err(internal_error("fetch bird_count_history"))?
        .ok_or(reqwest::StatusCode::NOT_FOUND)?;

    if txn.get_database_backend() == DbBackend::Postgres
        && txn
            .query_one(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT 1 FROM batch_daily_records WHERE mortality_id=$1",
                [record_id.into()],
            ))
            .await
            .map_err(internal_error("check visit mortality"))?
            .is_some()
    {
        return Err(StatusCode::CONFLICT);
    }
    // Manual history rows have their own ledger movement(s) and reverse all of
    // them once. Auto-generated allocation history rows do not (their movement
    // lives on the allocation), and legacy rows predating the ledger are
    // already in the verified opening count; both delete without changing stock.
    if let Err(e) = reverse_if_ledgered(
        &txn,
        batch_id,
        "bird_count_history",
        record_id,
        Some(actor_id),
        Utc::now().date_naive(),
        format!("Reversal of bird count history #{}", record_id),
    )
    .await
    {
        let _ = txn.rollback().await;
        return Err(match e {
            BirdLedgerError::Db(_) => reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            _ => reqwest::StatusCode::BAD_REQUEST,
        });
    }

    // Delete the record
    bird_count_history::Entity::delete_by_id(record_id)
        .exec(&txn)
        .await
        .map_err(internal_error("delete bird_count_history"))?;

    txn.commit()
        .await
        .map_err(internal_error("commit transaction"))?;

    Ok(StatusCode::NO_CONTENT)
}
