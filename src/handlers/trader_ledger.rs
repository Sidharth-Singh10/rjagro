use std::collections::HashMap;

use crate::consts::round_money;
use chrono::{NaiveDate, Utc};
use entity::sea_orm_active_enums::{LedgerEntryType, OrderStatus, PaymentMode, UserRole};
use entity::{app_traders, orders, trader_ledger_entries, traders};
use sea_orm::prelude::Decimal;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, Set,
};
use uuid::Uuid;

use crate::handlers::payment_idempotency::{
    claim_payment, complete_and_commit, ledger_payment_fingerprint, parse_actor_id,
    parse_idempotency_key, rollback, ClaimOutcome, PaymentClaim, ENDPOINT_LEDGER_PAYMENT,
};
use crate::handlers::traders::{insert_trader_payment_record, post_trader_payment_journal};

use crate::models::{
    CreateTraderPaymentPayload, LedgerEntryView, LedgerStatementQuery, TraderLedgerResponse,
};
use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    Json,
};

/// Admin/Accountant/Supervisor may view any trader; a Trader may only access their own ledger.
fn authorize_ledger_read(role: &UserRole, sub: &str, trader_id: i32) -> Result<(), StatusCode> {
    match role {
        UserRole::Admin | UserRole::Accountant | UserRole::Supervisor => Ok(()),
        UserRole::Trader => {
            let uid = sub.parse::<i32>().map_err(|_| StatusCode::UNAUTHORIZED)?;
            if uid == trader_id {
                Ok(())
            } else {
                Err(StatusCode::FORBIDDEN)
            }
        }
    }
}

/// Only staff may record/finalize trader payments; Traders cannot write to the ledger,
/// not even for their own trader account.
pub(crate) fn authorize_payment_write(role: &UserRole) -> Result<(), StatusCode> {
    match role {
        UserRole::Admin | UserRole::Accountant | UserRole::Supervisor => Ok(()),
        UserRole::Trader => Err(StatusCode::FORBIDDEN),
    }
}

fn payment_mode_str(m: Option<PaymentMode>) -> String {
    match m {
        Some(PaymentMode::Cash) => "cash".to_string(),
        Some(PaymentMode::Bank) => "bank".to_string(),
        None => String::new(),
    }
}

fn debit_date(o: &orders::Model) -> NaiveDate {
    o.confirmed_at.unwrap_or(o.created_at).date_naive()
}

/// GET /ledger/traders/{id}
pub async fn trader_ledger_handler(
    State(db): State<DatabaseConnection>,
    Path(trader_id): Path<i32>,
    Extension(sub): Extension<String>,
    Extension(role): Extension<UserRole>,
) -> Result<Json<TraderLedgerResponse>, StatusCode> {
    authorize_ledger_read(&role, &sub, trader_id)?;
    Ok(Json(build_ledger(&db, trader_id, None, None).await?))
}

/// GET /ledger/traders/{id}/statement?from&to
pub async fn trader_statement_handler(
    State(db): State<DatabaseConnection>,
    Path(trader_id): Path<i32>,
    Query(params): Query<LedgerStatementQuery>,
    Extension(sub): Extension<String>,
    Extension(role): Extension<UserRole>,
) -> Result<Json<TraderLedgerResponse>, StatusCode> {
    authorize_ledger_read(&role, &sub, trader_id)?;
    Ok(Json(
        build_ledger(&db, trader_id, params.from, params.to).await?,
    ))
}

/// POST /ledger/traders/{id}/payments
pub async fn create_trader_payment_handler(
    State(db): State<DatabaseConnection>,
    Path(trader_id): Path<i32>,
    Extension(sub): Extension<String>,
    Extension(role): Extension<UserRole>,
    Json(payload): Json<CreateTraderPaymentPayload>,
) -> Result<Json<LedgerEntryView>, StatusCode> {
    // Deny forbidden writes before any database access (or subject parsing).
    authorize_payment_write(&role)?;
    let actor_id = parse_actor_id(&sub)?;
    let idempotency_key = parse_idempotency_key(payload.idempotency_key.as_deref())?;

    if payload.amount <= Decimal::ZERO {
        return Err(StatusCode::BAD_REQUEST);
    }
    // Receipts, journals and account balances all use 2-decimal money precision.
    let amount = round_money(payload.amount);
    if amount <= Decimal::ZERO {
        return Err(StatusCode::BAD_REQUEST);
    }

    let (mode, mode_text) = match payload.payment_mode.to_lowercase().as_str() {
        "cash" => (PaymentMode::Cash, "cash"),
        "bank" => (PaymentMode::Bank, "bank"),
        _ => return Err(StatusCode::BAD_REQUEST),
    };

    let request_hash = ledger_payment_fingerprint(
        trader_id,
        payload.amount,
        mode_text,
        payload.screenshot_url.as_deref(),
    );
    let claim = PaymentClaim {
        actor_id,
        endpoint: ENDPOINT_LEDGER_PAYMENT,
        idempotency_key,
        trader_id,
        request_hash,
    };

    let (txn, claim_id) = match claim_payment(&db, &claim).await? {
        ClaimOutcome::Replay { result_id } => {
            let entry = trader_ledger_entries::Entity::find_by_id(result_id)
                .one(&db)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
            return Ok(Json(ledger_entry_view_from_model(&entry)));
        }
        ClaimOutcome::Claimed { txn, claim_id } => (txn, claim_id),
    };

    let effect = async {
        let view =
            post_app_ledger_payment(&txn, trader_id, actor_id, &payload, amount, mode, mode_text)
                .await?;
        let result_id = view.id.ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
        Ok::<_, StatusCode>((result_id, view))
    }
    .await;

    match effect {
        Ok((result_id, view)) => {
            complete_and_commit(txn, claim_id, result_id).await?;
            Ok(Json(view))
        }
        Err(status) => {
            rollback(txn).await;
            Err(status)
        }
    }
}

async fn post_app_ledger_payment(
    txn: &DatabaseTransaction,
    trader_id: i32,
    actor_id: i32,
    payload: &CreateTraderPaymentPayload,
    amount: Decimal,
    mode: PaymentMode,
    mode_text: &str,
) -> Result<LedgerEntryView, StatusCode> {
    let app_trader = app_traders::Entity::find_by_id(trader_id)
        .one(txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;

    let legacy_trader_id = app_trader.linked_trader_id.ok_or(StatusCode::BAD_REQUEST)?;
    if traders::Entity::find_by_id(legacy_trader_id)
        .one(txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .is_none()
    {
        return Err(StatusCode::BAD_REQUEST);
    }

    let entry = trader_ledger_entries::ActiveModel {
        trader_id: Set(trader_id),
        order_id: Set(None),
        entry_type: Set(LedgerEntryType::Payment),
        amount: Set(amount),
        payment_mode: Set(Some(mode)),
        screenshot_url: Set(payload.screenshot_url.clone()),
        ..Default::default()
    }
    .insert(txn)
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let receipt_link = format!("app-ledger-{}", entry.id);
    let payment_date = Utc::now().date_naive();
    let txn_group_id = Uuid::new_v4();

    let receipt = insert_trader_payment_record(
        txn,
        legacy_trader_id,
        amount,
        payment_date,
        Some(mode_text.to_string()),
        Some(receipt_link.clone()),
        Some(format!("App ledger payment #{}", entry.id)),
        Some(actor_id),
        txn_group_id,
    )
    .await?;

    post_trader_payment_journal(
        txn,
        legacy_trader_id,
        amount,
        payment_date,
        receipt.payment_id,
        txn_group_id,
        Some(receipt_link),
        actor_id,
    )
    .await?;

    Ok(LedgerEntryView {
        id: Some(entry.id),
        order_id: None,
        inquiry_number: None,
        entry_type: "payment".to_string(),
        amount: entry.amount,
        payment_mode: Some(mode_text.to_string()),
        screenshot_url: entry.screenshot_url,
        created_at: entry.created_at,
    })
}

fn ledger_entry_view_from_model(entry: &trader_ledger_entries::Model) -> LedgerEntryView {
    LedgerEntryView {
        id: Some(entry.id),
        order_id: entry.order_id,
        inquiry_number: None,
        entry_type: "payment".to_string(),
        amount: entry.amount,
        payment_mode: Some(payment_mode_str(entry.payment_mode.clone())),
        screenshot_url: entry.screenshot_url.clone(),
        created_at: entry.created_at,
    }
}

/// Debits are derived from CONFIRMED orders; payments come from the
/// trader_ledger_entries table. Date filters only restrict the displayed
/// entries; complete-history totals and the current balance stay authoritative,
/// while opening/period/closing balances describe the selected range.
async fn build_ledger(
    db: &DatabaseConnection,
    trader_id: i32,
    from: Option<NaiveDate>,
    to: Option<NaiveDate>,
) -> Result<TraderLedgerResponse, StatusCode> {
    let order_charges = orders::Entity::find()
        .filter(orders::Column::TraderId.eq(trader_id))
        .filter(
            orders::Column::Status
                .is_in([OrderStatus::Confirmed, OrderStatus::Reversed]),
        )
        .all(db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let order_void_dates: HashMap<i32, sea_orm::prelude::DateTimeWithTimeZone> =
        crate::handlers::batch_sales::order_sale_voids_for_trader(db, trader_id)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .into_iter()
            .map(|row| (row.order_id, row.voided_at))
            .collect();

    let payments = trader_ledger_entries::Entity::find()
        .filter(trader_ledger_entries::Column::TraderId.eq(trader_id))
        .filter(trader_ledger_entries::Column::EntryType.eq(LedgerEntryType::Payment))
        .all(db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // Manual debits (e.g. batch sales recorded directly from the web app)
    // are stored in trader_ledger_entries with entry_type = debit.
    let manual_debits = trader_ledger_entries::Entity::find()
        .filter(trader_ledger_entries::Column::TraderId.eq(trader_id))
        .filter(trader_ledger_entries::Column::EntryType.eq(LedgerEntryType::Debit))
        .all(db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // A voided direct sale keeps its original debit row and appends a
    // reversal row linked to the same sale. Reversals reduce net debits and
    // are shown in history; payments remain untouched as available credit.
    let manual_reversals = trader_ledger_entries::Entity::find()
        .filter(trader_ledger_entries::Column::TraderId.eq(trader_id))
        .filter(trader_ledger_entries::Column::EntryType.eq(LedgerEntryType::Reversal))
        .all(db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let in_range = |d: NaiveDate| -> bool {
        let ok_from = from.map(|f| d >= f).unwrap_or(true);
        let ok_to = to.map(|t| d <= t).unwrap_or(true);
        ok_from && ok_to
    };

    // One event per ledger movement, keeping its effective date and signed
    // contribution. `debit_delta` is positive for debits and negative for
    // reversals; `payment_delta` is positive for payments. Balance convention:
    // positive = amount due from the trader, negative = trader credit.
    struct LedgerEvent {
        view: LedgerEntryView,
        date: NaiveDate,
        debit_delta: Decimal,
        payment_delta: Decimal,
    }

    let mut events: Vec<LedgerEvent> = Vec::new();

    for o in order_charges {
        let amount = o.total_amount.unwrap_or_default();
        let debit_at = o.confirmed_at.unwrap_or(o.created_at);
        let date = debit_date(&o);
        events.push(LedgerEvent {
            view: LedgerEntryView {
                id: None,
                order_id: Some(o.order_id),
                inquiry_number: Some(o.inquiry_number.clone()),
                entry_type: "debit".to_string(),
                amount,
                payment_mode: None,
                screenshot_url: None,
                created_at: debit_at,
            },
            date,
            debit_delta: amount,
            payment_delta: Decimal::ZERO,
        });

        // A reversed order sale keeps its pre-void debit in history and gets
        // a compensating reversal dated on the actual void date, so the
        // lifetime net is zero instead of the historical debit disappearing.
        if o.status == OrderStatus::Reversed {
            let voided_at = *order_void_dates
                .get(&o.order_id)
                .ok_or(StatusCode::CONFLICT)?;
            events.push(LedgerEvent {
                view: LedgerEntryView {
                    id: None,
                    order_id: Some(o.order_id),
                    inquiry_number: Some(o.inquiry_number),
                    entry_type: "reversal".to_string(),
                    amount,
                    payment_mode: None,
                    screenshot_url: None,
                    created_at: voided_at,
                },
                date: voided_at.date_naive(),
                debit_delta: -amount,
                payment_delta: Decimal::ZERO,
            });
        }
    }

    for p in payments {
        let date = p.created_at.date_naive();
        events.push(LedgerEvent {
            view: LedgerEntryView {
                id: Some(p.id),
                order_id: p.order_id,
                inquiry_number: None,
                entry_type: "payment".to_string(),
                amount: p.amount,
                payment_mode: Some(payment_mode_str(p.payment_mode)),
                screenshot_url: p.screenshot_url,
                created_at: p.created_at,
            },
            date,
            debit_delta: Decimal::ZERO,
            payment_delta: p.amount,
        });
    }

    for d in manual_debits {
        let date = d.created_at.date_naive();
        events.push(LedgerEvent {
            view: LedgerEntryView {
                id: Some(d.id),
                order_id: d.order_id,
                inquiry_number: None,
                entry_type: "debit".to_string(),
                amount: d.amount,
                payment_mode: None,
                screenshot_url: None,
                created_at: d.created_at,
            },
            date,
            debit_delta: d.amount,
            payment_delta: Decimal::ZERO,
        });
    }

    for r in manual_reversals {
        let date = r.created_at.date_naive();
        events.push(LedgerEvent {
            view: LedgerEntryView {
                id: Some(r.id),
                order_id: r.order_id,
                inquiry_number: None,
                entry_type: "reversal".to_string(),
                amount: r.amount,
                payment_mode: None,
                screenshot_url: None,
                created_at: r.created_at,
            },
            date,
            debit_delta: -r.amount,
            payment_delta: Decimal::ZERO,
        });
    }

    let mut total_debits = Decimal::ZERO;
    let mut total_payments = Decimal::ZERO;
    let mut opening_balance = Decimal::ZERO;
    let mut period_debits = Decimal::ZERO;
    let mut period_payments = Decimal::ZERO;
    let mut closing_balance = Decimal::ZERO;
    let mut entries: Vec<LedgerEntryView> = Vec::new();

    for event in events {
        // Complete-history aggregates are never narrowed by statement dates.
        total_debits += event.debit_delta;
        total_payments += event.payment_delta;

        let signed_delta = event.debit_delta - event.payment_delta;

        if from.map(|start| event.date < start).unwrap_or(false) {
            opening_balance += signed_delta;
        }
        if to.map(|end| event.date <= end).unwrap_or(false) {
            closing_balance += signed_delta;
        }
        if in_range(event.date) {
            period_debits += event.debit_delta;
            period_payments += event.payment_delta;
            entries.push(event.view);
        }
    }

    entries.sort_by(|a, b| b.created_at.cmp(&a.created_at));

    let current_balance = total_debits - total_payments;
    let period_movement = period_debits - period_payments;
    // With no end bound the selected period extends through the latest entry,
    // so closing equals the authoritative current balance.
    let closing_balance = if to.is_some() {
        closing_balance
    } else {
        current_balance
    };

    Ok(TraderLedgerResponse {
        trader_id,
        total_debits,
        total_payments,
        balance: current_balance,
        current_balance,
        opening_balance,
        period_debits,
        period_payments,
        period_movement,
        closing_balance,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sea_orm::{ConnectOptions, Database};
    use std::time::Duration;

    async fn unreachable_lazy_db() -> DatabaseConnection {
        let mut opt = ConnectOptions::new("postgres://test:test@127.0.0.1:1/test");
        opt.connect_lazy(true)
            .max_connections(1)
            .connect_timeout(Duration::from_millis(50))
            .acquire_timeout(Duration::from_millis(50));
        Database::connect(opt).await.expect("lazy connection")
    }

    const KEY: &str = "3f4c3f7e-9d2a-4c5b-8a11-7b2f9d0e1a2b";

    fn payment_payload() -> CreateTraderPaymentPayload {
        CreateTraderPaymentPayload {
            amount: Decimal::from(100),
            payment_mode: "cash".to_string(),
            screenshot_url: None,
            idempotency_key: Some(KEY.to_string()),
        }
    }

    #[test]
    fn trader_cannot_finalize_payments_but_staff_can() {
        assert_eq!(
            authorize_payment_write(&UserRole::Trader),
            Err(StatusCode::FORBIDDEN)
        );
        for role in [UserRole::Admin, UserRole::Accountant, UserRole::Supervisor] {
            assert_eq!(authorize_payment_write(&role), Ok(()));
        }
    }

    #[test]
    fn ledger_reads_preserve_own_trader_and_staff_access() {
        for role in [UserRole::Admin, UserRole::Accountant, UserRole::Supervisor] {
            assert_eq!(authorize_ledger_read(&role, "999", 7), Ok(()));
        }
        assert_eq!(authorize_ledger_read(&UserRole::Trader, "7", 7), Ok(()));
        assert_eq!(
            authorize_ledger_read(&UserRole::Trader, "7", 8),
            Err(StatusCode::FORBIDDEN)
        );
    }

    #[tokio::test]
    async fn trader_payment_is_forbidden_before_database_access() {
        let db = unreachable_lazy_db().await;
        // Use the Trader's own trader_id: own-ledger reads must not grant write access.
        let result = create_trader_payment_handler(
            State(db),
            Path(7),
            Extension("7".to_string()),
            Extension(UserRole::Trader),
            Json(payment_payload()),
        )
        .await;
        assert_eq!(result.map(|_| ()), Err(StatusCode::FORBIDDEN));
    }

    #[tokio::test]
    async fn staff_payments_pass_authorization_and_reach_database() {
        for role in [UserRole::Admin, UserRole::Accountant, UserRole::Supervisor] {
            let db = unreachable_lazy_db().await;
            let result = create_trader_payment_handler(
                State(db),
                Path(7),
                Extension("42".to_string()),
                Extension(role),
                Json(payment_payload()),
            )
            .await;
            // Authorization/key validation pass; the unreachable DB fails to claim the idempotency key.
            assert_eq!(result.map(|_| ()), Err(StatusCode::INTERNAL_SERVER_ERROR));
        }
    }

    #[tokio::test]
    async fn trader_denial_wins_before_subject_parsing_and_database_access() {
        let db = unreachable_lazy_db().await;
        let result = create_trader_payment_handler(
            State(db),
            Path(7),
            Extension("not-a-user-id".to_string()),
            Extension(UserRole::Trader),
            Json(payment_payload()),
        )
        .await;
        assert_eq!(result.map(|_| ()), Err(StatusCode::FORBIDDEN));
    }

    #[tokio::test]
    async fn staff_payment_requires_numeric_authenticated_subject_before_database() {
        let db = unreachable_lazy_db().await;
        let result = create_trader_payment_handler(
            State(db),
            Path(7),
            Extension("not-a-user-id".to_string()),
            Extension(UserRole::Admin),
            Json(payment_payload()),
        )
        .await;
        assert_eq!(result.map(|_| ()), Err(StatusCode::UNAUTHORIZED));
    }

    async fn statement_test_db() -> DatabaseConnection {
        use sea_orm::{ConnectionTrait, DbBackend, Statement};

        let db = crate::handlers::test_support::test_db().await;
        db.execute(Statement::from_string(
            DbBackend::Sqlite,
            r#"CREATE TABLE trader_ledger_entries (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                trader_id INTEGER NOT NULL,
                order_id INTEGER,
                batch_sale_id INTEGER,
                type TEXT NOT NULL,
                amount REAL NOT NULL,
                payment_mode TEXT,
                screenshot_url TEXT,
                created_at TEXT NOT NULL
            )"#,
        ))
        .await
        .expect("create trader_ledger_entries");
        db
    }

    fn ledger_ts(raw: &str) -> chrono::DateTime<chrono::FixedOffset> {
        chrono::DateTime::parse_from_rfc3339(raw).expect("timestamp")
    }

    async fn insert_confirmed_order(
        db: &DatabaseConnection,
        id: i32,
        amount: &str,
        created_at: &str,
        confirmed_at: &str,
    ) {
        orders::ActiveModel {
            order_id: Set(id),
            inquiry_number: Set(format!("INQ-{id}")),
            trader_id: Set(1),
            batch_id: Set(1),
            timeslot_id: Set(1),
            requested_weight: Set(Decimal::from(10)),
            status: Set(OrderStatus::Confirmed),
            actual_weight: Set(Some(Decimal::from(10))),
            actual_birds: Set(Some(1)),
            entry_rate: Set(Some(Decimal::from(1))),
            total_amount: Set(Some(amount.parse::<Decimal>().expect("amount"))),
            rejection_reason: Set(None),
            created_at: Set(ledger_ts(created_at)),
            weight_entered_at: Set(None),
            confirmed_at: Set(Some(ledger_ts(confirmed_at))),
            cancelled_at: Set(None),
            rejected_at: Set(None),
            expired_at: Set(None),
        }
        .insert(db)
        .await
        .expect("insert confirmed order");
    }

    async fn insert_ledger_entry(
        db: &DatabaseConnection,
        entry_type: LedgerEntryType,
        amount: &str,
        created_at: &str,
    ) {
        trader_ledger_entries::ActiveModel {
            trader_id: Set(1),
            order_id: Set(None),
            batch_sale_id: Set(None),
            entry_type: Set(entry_type),
            amount: Set(amount.parse::<Decimal>().expect("amount")),
            payment_mode: Set(None),
            screenshot_url: Set(None),
            created_at: Set(ledger_ts(created_at)),
            ..Default::default()
        }
        .insert(db)
        .await
        .expect("insert ledger entry");
    }

    async fn read_statement(
        db: &DatabaseConnection,
        from: Option<&str>,
        to: Option<&str>,
    ) -> TraderLedgerResponse {
        let from = from.map(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").unwrap());
        let to = to.map(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").unwrap());
        trader_statement_handler(
            State(db.clone()),
            Path(1),
            Query(LedgerStatementQuery { from, to }),
            Extension("1".to_string()),
            Extension(UserRole::Admin),
        )
        .await
        .expect("read statement")
        .0
    }

    #[tokio::test]
    async fn filtered_statement_keeps_old_debt_and_current_outstanding() {
        let db = statement_test_db().await;
        insert_confirmed_order(&db, 1, "10000.00", "2027-01-05T10:00:00+00:00", "2027-01-05T11:00:00+00:00").await;
        insert_ledger_entry(
            &db,
            LedgerEntryType::Payment,
            "1000.00",
            "2027-02-10T09:00:00+00:00",
        )
        .await;

        let statement = read_statement(&db, Some("2027-02-01"), Some("2027-02-28")).await;
        assert_eq!(statement.entries.len(), 1);
        assert_eq!(statement.entries[0].entry_type, "payment");
        assert_eq!(statement.entries[0].amount, Decimal::from(1000));

        // Complete-history totals and current outstanding stay authoritative.
        assert_eq!(statement.total_debits, Decimal::from(10000));
        assert_eq!(statement.total_payments, Decimal::from(1000));
        assert_eq!(statement.balance, Decimal::from(9000));
        assert_eq!(statement.current_balance, Decimal::from(9000));

        // The selected month starts at 10000, moves -1000, ends at 9000.
        assert_eq!(statement.opening_balance, Decimal::from(10000));
        assert_eq!(statement.period_debits, Decimal::ZERO);
        assert_eq!(statement.period_payments, Decimal::from(1000));
        assert_eq!(statement.period_movement, Decimal::from(-1000));
        assert_eq!(statement.closing_balance, Decimal::from(9000));

        let unfiltered = read_statement(&db, None, None).await;
        assert_eq!(unfiltered.total_debits, Decimal::from(10000));
        assert_eq!(unfiltered.total_payments, Decimal::from(1000));
        assert_eq!(unfiltered.balance, Decimal::from(9000));
        assert_eq!(unfiltered.opening_balance, Decimal::ZERO);
        assert_eq!(unfiltered.period_movement, Decimal::from(9000));
        assert_eq!(unfiltered.closing_balance, Decimal::from(9000));
        assert_eq!(unfiltered.entries.len(), 2);
    }

    #[tokio::test]
    async fn statement_separates_opening_period_closing_and_later_current_activity() {
        let db = statement_test_db().await;
        insert_confirmed_order(&db, 1, "10000.00", "2027-01-05T10:00:00+00:00", "2027-01-05T11:00:00+00:00").await;
        insert_ledger_entry(
            &db,
            LedgerEntryType::Payment,
            "1000.00",
            "2027-02-10T09:00:00+00:00",
        )
        .await;
        // Activity after the selected end must not change closing for that end.
        insert_ledger_entry(
            &db,
            LedgerEntryType::Payment,
            "500.00",
            "2027-03-15T09:00:00+00:00",
        )
        .await;

        let february = read_statement(&db, Some("2027-02-01"), Some("2027-02-28")).await;
        assert_eq!(february.opening_balance, Decimal::from(10000));
        assert_eq!(february.period_movement, Decimal::from(-1000));
        assert_eq!(february.closing_balance, Decimal::from(9000));
        assert_eq!(february.current_balance, Decimal::from(8500));
        assert_eq!(february.balance, Decimal::from(8500));
        assert_eq!(february.total_payments, Decimal::from(1500));

        // Empty period: no entries, zero movement, but balances remain coherent.
        let april = read_statement(&db, Some("2027-04-01"), Some("2027-04-30")).await;
        assert!(april.entries.is_empty());
        assert_eq!(april.opening_balance, Decimal::from(8500));
        assert_eq!(april.period_debits, Decimal::ZERO);
        assert_eq!(april.period_payments, Decimal::ZERO);
        assert_eq!(april.period_movement, Decimal::ZERO);
        assert_eq!(april.closing_balance, Decimal::from(8500));
        assert_eq!(april.current_balance, Decimal::from(8500));
        assert_eq!(april.balance, Decimal::from(8500));

        // Inclusive boundaries: the payment on the 10th is in the period and
        // excluded from the opening before that date.
        let boundary = read_statement(&db, Some("2027-02-10"), Some("2027-02-10")).await;
        assert_eq!(boundary.entries.len(), 1);
        assert_eq!(boundary.opening_balance, Decimal::from(10000));
        assert_eq!(boundary.period_movement, Decimal::from(-1000));
        assert_eq!(boundary.closing_balance, Decimal::from(9000));
    }

    #[tokio::test]
    async fn statement_preserves_credit_and_manual_debit_reversal_semantics() {
        let db = statement_test_db().await;
        insert_confirmed_order(&db, 1, "10000.00", "2027-01-05T10:00:00+00:00", "2027-01-05T11:00:00+00:00").await;
        insert_ledger_entry(
            &db,
            LedgerEntryType::Debit,
            "500.00",
            "2027-01-10T09:00:00+00:00",
        )
        .await;
        insert_ledger_entry(
            &db,
            LedgerEntryType::Reversal,
            "500.00",
            "2027-01-20T09:00:00+00:00",
        )
        .await;
        insert_ledger_entry(
            &db,
            LedgerEntryType::Payment,
            "12000.00",
            "2027-02-15T09:00:00+00:00",
        )
        .await;

        // A period containing the reversal shows it as negative period movement
        // against the opening balance that already includes the original debit.
        let january_reversal = read_statement(&db, Some("2027-01-15"), Some("2027-01-25")).await;
        assert_eq!(january_reversal.entries.len(), 1);
        assert_eq!(january_reversal.entries[0].entry_type, "reversal");
        assert_eq!(january_reversal.opening_balance, Decimal::from(10500));
        assert_eq!(january_reversal.period_debits, Decimal::from(-500));
        assert_eq!(january_reversal.period_movement, Decimal::from(-500));
        assert_eq!(january_reversal.closing_balance, Decimal::from(10000));
        // Later 12000 payment leaves a 2000 credit, reflected only in current.
        assert_eq!(january_reversal.current_balance, Decimal::from(-2000));
        assert_eq!(january_reversal.total_debits, Decimal::from(10000));
        assert_eq!(january_reversal.total_payments, Decimal::from(12000));

        let february = read_statement(&db, Some("2027-02-01"), Some("2027-02-28")).await;
        assert_eq!(february.opening_balance, Decimal::from(10000));
        assert_eq!(february.period_payments, Decimal::from(12000));
        assert_eq!(february.period_movement, Decimal::from(-12000));
        assert_eq!(february.closing_balance, Decimal::from(-2000));
        assert_eq!(february.current_balance, Decimal::from(-2000));
        assert_eq!(february.balance, Decimal::from(-2000));
    }

    #[tokio::test]
    async fn statement_keeps_confirmed_debit_and_reversal_on_their_own_dates() {
        use sea_orm::ConnectionTrait;

        let db = statement_test_db().await;
        orders::ActiveModel {
            order_id: Set(2),
            inquiry_number: Set("INQ-2".to_string()),
            trader_id: Set(1),
            batch_id: Set(1),
            timeslot_id: Set(1),
            requested_weight: Set(Decimal::from(10)),
            status: Set(OrderStatus::Reversed),
            actual_weight: Set(Some(Decimal::from(10))),
            actual_birds: Set(Some(1)),
            entry_rate: Set(Some(Decimal::from(1))),
            total_amount: Set(Some(Decimal::from(10000))),
            rejection_reason: Set(None),
            created_at: Set(ledger_ts("2027-01-05T10:00:00+00:00")),
            weight_entered_at: Set(None),
            confirmed_at: Set(Some(ledger_ts("2027-01-05T11:00:00+00:00"))),
            cancelled_at: Set(None),
            rejected_at: Set(None),
            expired_at: Set(None),
        }
        .insert(&db)
        .await
        .expect("insert reversed order");
        db.execute_unprepared(
            "INSERT INTO batch_sales (
                id, item_code, batch_id, trader_id, app_trader_id, avg_weight, rate,
                quantity, value, payment_type, sale_date, created_at, order_id, sale_origin
             ) VALUES (
                10, 'DC101', 1, 10, 1, 1, 1, 1, 10000, 'RECEIVABLE',
                '2027-01-05', '2027-01-05T11:00:00+00:00', 2, 'ORDER'
             )",
        )
        .await
        .expect("insert sale");
        db.execute_unprepared(
            "INSERT INTO batch_sale_voids (void_id, sale_id, reason, voided_by, voided_at, txn_group_id)
             VALUES (1, 10, 'void', 1, '2027-02-20T12:00:00+00:00', '00000000-0000-0000-0000-000000000002')",
        )
        .await
        .expect("insert void");

        let january = read_statement(&db, Some("2027-01-01"), Some("2027-01-31")).await;
        assert_eq!(january.entries.len(), 1);
        assert_eq!(january.entries[0].entry_type, "debit");
        assert_eq!(january.period_debits, Decimal::from(10000));
        assert_eq!(january.closing_balance, Decimal::from(10000));
        // Complete-history net is zero after the later void.
        assert_eq!(january.total_debits, Decimal::ZERO);
        assert_eq!(january.current_balance, Decimal::ZERO);

        let february = read_statement(&db, Some("2027-02-01"), Some("2027-02-28")).await;
        assert_eq!(february.entries.len(), 1);
        assert_eq!(february.entries[0].entry_type, "reversal");
        assert_eq!(february.opening_balance, Decimal::from(10000));
        assert_eq!(february.period_debits, Decimal::from(-10000));
        assert_eq!(february.period_movement, Decimal::from(-10000));
        assert_eq!(february.closing_balance, Decimal::ZERO);
        assert_eq!(february.current_balance, Decimal::ZERO);
    }
}
