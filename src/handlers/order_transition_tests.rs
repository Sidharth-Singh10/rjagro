//! PostgreSQL concurrency integration tests for order transitions and batch closure.
//!
//! These tests are skipped unless `RJAGRO_TEST_DATABASE_URL` is explicitly set
//! to an isolated test database whose name contains "test". They never use the
//! application database or production credentials.
//!
//! Prepare a disposable database from the repo SQL files, then run e.g.:
//!   RJAGRO_TEST_DATABASE_URL=postgres://postgres@127.0.0.1:55432/rjagro_test \
//!     cargo test --offline order_transition_tests -- --nocapture --test-threads=1

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono::Utc;
use entity::sea_orm_active_enums::{LedgerEntryType, OrderStatus, PaymentType, UserRole};
use entity::{
    audit_log, batch_closure_summary, batch_sales, batches, ledger_entries, orders,
    trader_ledger_entries, trader_payments,
};
use sea_orm::prelude::Decimal;
use sea_orm::{
    ColumnTrait, ConnectionTrait, Database, DatabaseConnection, DbBackend, EntityTrait,
    PaginatorTrait, QueryFilter, QueryOrder, QuerySelect, Statement, TransactionTrait, Value,
};

use super::batch_sales::create_batch_sale;
use super::batches::close_batch_handler;
use super::supervisor_app::{
    clear_weight_handler, close_order_handler, enter_weight_handler, reject_order_handler,
};
use super::trader_app::{cancel_order_handler, create_order_handler};
use super::trader_ledger::create_trader_payment_handler;
use crate::models::{
    ClearWeightQuery, CloseOrderPayload, CreateBatchSale, CreateOrderPayload,
    CreateTraderPaymentPayload, RejectOrderPayload, WeightPayload,
};

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static UNIQUE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
struct Fixture {
    supervisor_id: i32,
    legacy_trader_id: i32,
    app_trader_id: i32,
    batch_id: i32,
    timeslot_id: i32,
    order_id: Option<i32>,
}

fn dec(raw: &str) -> Decimal {
    raw.parse().expect("decimal")
}

fn unique_token() -> String {
    let n = UNIQUE_COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!("{:x}{:x}", (nanos as u64) ^ n, n)
}

fn unique_phone() -> String {
    let n = UNIQUE_COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos() as u64;
    format!(
        "9{:09}",
        (nanos.wrapping_add(n.wrapping_mul(7919))) % 1_000_000_000
    )
}

fn test_db_url() -> Option<String> {
    match std::env::var("RJAGRO_TEST_DATABASE_URL") {
        Ok(url) if !url.trim().is_empty() => Some(url),
        _ => {
            eprintln!("skipping: RJAGRO_TEST_DATABASE_URL is not set");
            None
        }
    }
}

async fn connect_test_db() -> Option<DatabaseConnection> {
    let url = test_db_url()?;
    let database_name = url
        .rsplit('/')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");
    assert!(
        database_name.to_ascii_lowercase().contains("test"),
        "refusing to run integration tests against non-test database '{database_name}'"
    );

    let mut opt = sea_orm::ConnectOptions::new(url);
    opt.max_connections(20)
        .min_connections(1)
        .acquire_timeout(Duration::from_secs(10));
    Some(
        Database::connect(opt)
            .await
            .expect("connect isolated test database"),
    )
}

async fn exec_sql(db: &DatabaseConnection, sql: &str, values: Vec<Value>) {
    db.execute(Statement::from_sql_and_values(
        DbBackend::Postgres,
        sql,
        values,
    ))
    .await
    .expect("execute sql");
}

async fn query_i32(db: &DatabaseConnection, sql: &str, values: Vec<Value>) -> i32 {
    let row = db
        .query_one(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await
        .expect("query row")
        .expect("returning row");
    row.try_get("", "id").expect("id column")
}

async fn ensure_reference_rows(db: &DatabaseConnection) {
    // rjagro_schema_backup.sql predates the current farms entity (`location`);
    // keep an isolated test database loaded from that base dump compatible.
    exec_sql(
        db,
        "ALTER TABLE farms ADD COLUMN IF NOT EXISTS location text",
        vec![],
    )
    .await;
    exec_sql(
        db,
        "ALTER TABLE farms ADD COLUMN IF NOT EXISTS gmaps_url text",
        vec![],
    )
    .await;
    exec_sql(
        db,
        "INSERT INTO items (item_code, item_name, item_category, unit) \
         VALUES ('DC101', 'Broiler', 'finished_birds', 'kg') \
         ON CONFLICT (item_code) DO NOTHING",
        vec![],
    )
    .await;
    exec_sql(
        db,
        "INSERT INTO ledger_accounts (account_id, name, account_type, current_balance) VALUES \
         (101, 'Cash', 'asset', 0), \
         (108, 'Bird Sales Revenue', 'revenue', 0), \
         (110, 'Receivables', 'asset', 0) \
         ON CONFLICT (account_id) DO NOTHING",
        vec![],
    )
    .await;
}

async fn create_fixture(
    db: &DatabaseConnection,
    batch_status: &str,
    order_status: Option<OrderStatus>,
    with_summary: bool,
) -> Fixture {
    ensure_reference_rows(db).await;
    let token = unique_token();

    let supervisor_id = query_i32(
        db,
        "INSERT INTO users (name, email, password, role, phone) \
         VALUES ($1, $2, 'test-hash', 'supervisor', $3) RETURNING user_id AS id",
        vec![
            format!("Test Supervisor {token}").into(),
            format!("sup-{token}@example.test").into(),
            unique_phone().into(),
        ],
    )
    .await;

    let farmer_id = query_i32(
        db,
        "INSERT INTO farmers \
         (name, phone_number, address, bank_account_no, bank_name, ifsc_code, area_size) \
         VALUES ($1, $2, 'test', '000', 'Test Bank', 'TEST0000001', 1.00) RETURNING farmer_id AS id",
        vec![
            format!("Test Farmer {token}").into(),
            unique_phone().into(),
        ],
    )
    .await;

    let farm_id = query_i32(
        db,
        "INSERT INTO farms (farmer_id, code, name) VALUES ($1, $2, $3) RETURNING farm_id AS id",
        vec![
            farmer_id.into(),
            format!("T-{token}").into(),
            format!("Test Farm {token}").into(),
        ],
    )
    .await;

    let line_id = query_i32(
        db,
        "INSERT INTO production_lines (line_name, supervisor_id) \
         VALUES ($1, $2) RETURNING line_id AS id",
        vec![format!("Test Line {token}").into(), supervisor_id.into()],
    )
    .await;

    let legacy_trader_id = query_i32(
        db,
        "INSERT INTO traders \
         (name, phone_number, address, bank_account_no, bank_name, ifsc_code) \
         VALUES ($1, $2, 'test', '000', 'Test Bank', 'TEST0000001') RETURNING trader_id AS id",
        vec![
            format!("Legacy Trader {token}").into(),
            unique_phone().into(),
        ],
    )
    .await;

    let app_trader_id = query_i32(
        db,
        "INSERT INTO app_traders (email, name, phone, password_hash, linked_trader_id) \
         VALUES ($1, $2, $3, 'test-hash', $4) RETURNING id AS id",
        vec![
            format!("trader-{token}@example.test").into(),
            format!("App Trader {token}").into(),
            unique_phone().into(),
            legacy_trader_id.into(),
        ],
    )
    .await;

    let batch_id = query_i32(
        db,
        "INSERT INTO batches \
         (line_id, supervisor_id, farmer_id, start_date, end_date, initial_bird_count, \
          current_bird_count, status, farm_id, bird_ledger_opening_count, bird_ledger_reconciled_at, bird_ledger_reconciled_by) \
         VALUES ($1, $2, $3, CURRENT_DATE, CURRENT_DATE, 100, 100, $4::batch_status, $5, 100, now(), $2) \
         RETURNING batch_id AS id",
        vec![
            line_id.into(),
            supervisor_id.into(),
            farmer_id.into(),
            batch_status.to_string().into(),
            farm_id.into(),
        ],
    )
    .await;

    let timeslot_id = query_i32(
        db,
        "INSERT INTO timeslots (batch_id, slot_start, slot_end) \
         VALUES ($1, '09:00', '10:00') RETURNING timeslot_id AS id",
        vec![batch_id.into()],
    )
    .await;

    if with_summary {
        query_i32(
            db,
            "INSERT INTO batch_closure_summary \
             (batch_id, start_date, end_date, initial_chicken_count, \
              available_chicken_count, revenue, gross_profit) \
             VALUES ($1, CURRENT_DATE, CURRENT_DATE, 100, 100, 0, 0) RETURNING id AS id",
            vec![batch_id.into()],
        )
        .await;
    }

    let mut fixture = Fixture {
        supervisor_id,
        legacy_trader_id,
        app_trader_id,
        batch_id,
        timeslot_id,
        order_id: None,
    };

    if let Some(status) = order_status {
        fixture.order_id = Some(add_order(db, &fixture, status).await);
    }
    fixture
}

async fn add_order(db: &DatabaseConnection, fixture: &Fixture, status: OrderStatus) -> i32 {
    let inquiry = format!("INQ-{}", unique_token());
    let status_literal = match status {
        OrderStatus::Pending => "PENDING",
        OrderStatus::WeightEntered => "WEIGHT_ENTERED",
        OrderStatus::Confirmed => "CONFIRMED",
        OrderStatus::CancelledByTrader => "CANCELLED_BY_TRADER",
        OrderStatus::RejectedBySupervisor => "REJECTED_BY_SUPERVISOR",
        OrderStatus::Expired => "EXPIRED",
        OrderStatus::Reversed => "REVERSED",
    };
    let extras = if status == OrderStatus::WeightEntered {
        "5.00, 2, now()"
    } else {
        "NULL, NULL, NULL"
    };
    query_i32(
        db,
        &format!(
            "INSERT INTO orders \
             (inquiry_number, trader_id, batch_id, timeslot_id, requested_weight, status, \
              actual_weight, actual_birds, weight_entered_at) \
             VALUES ($1, $2, $3, $4, 10.00, '{status_literal}'::order_status, {extras}) \
             RETURNING order_id AS id"
        ),
        vec![
            inquiry.into(),
            fixture.app_trader_id.into(),
            fixture.batch_id.into(),
            fixture.timeslot_id.into(),
        ],
    )
    .await
}

async fn scalar_decimal(db: &DatabaseConnection, sql: &str, values: Vec<Value>) -> Decimal {
    let row = db
        .query_one(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            values,
        ))
        .await
        .expect("query decimal")
        .expect("decimal row");
    row.try_get("", "value").expect("value column")
}

async fn account_balance(db: &DatabaseConnection, account_id: i32) -> Decimal {
    scalar_decimal(
        db,
        "SELECT current_balance AS value FROM ledger_accounts WHERE account_id = $1",
        vec![account_id.into()],
    )
    .await
}

async fn summary_state(db: &DatabaseConnection, fixture: Fixture) -> (Decimal, i32) {
    let summary = batch_closure_summary::Entity::find()
        .filter(batch_closure_summary::Column::BatchId.eq(fixture.batch_id))
        .one(db)
        .await
        .expect("summary query")
        .expect("summary row");
    (summary.revenue, summary.available_chicken_count)
}

async fn audits_for(db: &DatabaseConnection, order_id: i32) -> Vec<audit_log::Model> {
    audit_log::Entity::find()
        .filter(audit_log::Column::OrderId.eq(order_id))
        .order_by_asc(audit_log::Column::AuditId)
        .all(db)
        .await
        .expect("audits")
}

async fn wait_for_lock_waiters(db: &DatabaseConnection, expected: i64) {
    for _ in 0..400 {
        let row = db
            .query_one(Statement::from_string(
                DbBackend::Postgres,
                "SELECT COUNT(*)::bigint AS n FROM pg_stat_activity \
                 WHERE datname = current_database() \
                   AND wait_event_type = 'Lock' \
                   AND pid <> pg_backend_pid()"
                    .to_string(),
            ))
            .await
            .expect("pg_stat_activity")
            .expect("count row");
        let waiters: i64 = row.try_get("", "n").expect("waiter count");
        if waiters >= expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {expected} blocked test sessions");
}

/// Hold the batch row FOR UPDATE so both handler futures are guaranteed to
/// reach the lock wait before either can win, then release both together.
async fn run_blocked<F1, F2, T1, T2>(
    db: &DatabaseConnection,
    batch_id: i32,
    first: F1,
    second: F2,
) -> (T1, T2)
where
    F1: Future<Output = T1> + Send + 'static,
    F2: Future<Output = T2> + Send + 'static,
    T1: Send + 'static,
    T2: Send + 'static,
{
    let mut blocker = db.begin().await.expect("begin blocker");
    batches::Entity::find_by_id(batch_id)
        .lock_exclusive()
        .one(&mut blocker)
        .await
        .expect("lock batch")
        .expect("batch exists");

    let first_handle = tokio::spawn(first);
    let second_handle = tokio::spawn(second);
    wait_for_lock_waiters(db, 2).await;
    blocker.commit().await.expect("release blocker");

    let (first_result, second_result) = tokio::join!(first_handle, second_handle);
    (
        first_result.expect("first task"),
        second_result.expect("second task"),
    )
}

/// Hold a ledger account row with a no-op atomic balance update (FOR NO KEY
/// UPDATE, compatible with the KEY SHARE locks that journal inserts take) so
/// both postings can insert ledger entries and then contend on the balance
/// update before the blocker is released. Times out on any lock-order cycle.
async fn run_blocked_on_account<F1, F2, T1, T2>(
    db: &DatabaseConnection,
    account_id: i32,
    first: F1,
    second: F2,
) -> (T1, T2)
where
    F1: Future<Output = T1> + Send + 'static,
    F2: Future<Output = T2> + Send + 'static,
    T1: Send + 'static,
    T2: Send + 'static,
{
    let blocker = db.begin().await.expect("begin blocker");
    let result = blocker
        .execute(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE ledger_accounts SET current_balance = current_balance WHERE account_id = $1",
            vec![account_id.into()],
        ))
        .await
        .expect("lock account");
    assert_eq!(result.rows_affected(), 1, "account exists");

    let first_handle = tokio::spawn(first);
    let second_handle = tokio::spawn(second);
    wait_for_lock_waiters(db, 2).await;
    blocker.commit().await.expect("release blocker");

    tokio::time::timeout(Duration::from_secs(10), async {
        let (first_result, second_result) = tokio::join!(first_handle, second_handle);
        (
            first_result.expect("first task"),
            second_result.expect("second task"),
        )
    })
    .await
    .expect("postings must complete without deadlock")
}

fn close_payload(weight: &str, birds: i32, rate: &str) -> CloseOrderPayload {
    CloseOrderPayload {
        expected_weight: Some(dec("5")),
        expected_birds: Some(2),
        correction_reason: Some("Reweighed".into()),
        actual_weight: dec(weight),
        actual_birds: birds,
        entry_rate: dec(rate),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn correction_requires_current_measurements_and_persists_reviewed_values() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;
    let f = create_fixture(&db, "live", Some(OrderStatus::WeightEntered), false).await;
    let id = f.order_id.unwrap();
    let submit = |payload| {
        close_order_handler(
            State(db.clone()),
            Path(id),
            Extension(f.supervisor_id.to_string()),
            Extension(UserRole::Supervisor),
            Json(payload),
        )
    };
    let mut stale = close_payload("6", 3, "10");
    stale.expected_birds = Some(4);
    assert_eq!(submit(stale).await.unwrap_err(), StatusCode::CONFLICT);
    let mut blank = close_payload("6", 3, "10");
    blank.correction_reason = Some("   ".into());
    assert_eq!(submit(blank).await.unwrap_err(), StatusCode::BAD_REQUEST);
    assert!(audits_for(&db, id).await.is_empty());
    let result = submit(close_payload("6", 3, "10")).await.unwrap().0;
    assert_eq!(result.status, "CONFIRMED");
    let audit = audits_for(&db, id).await;
    assert_eq!(audit.len(), 4);
    assert_eq!(audit[2].old_value.as_deref(), Some("5 kg, 2 birds"));
    assert_eq!(audit[2].new_value.as_deref(), Some("6 kg, 3 birds"));
    assert_eq!(audit[3].new_value.as_deref(), Some("Reweighed"));
    assert_eq!(audit[2].created_at, audit[3].created_at);
    assert!(audit
        .iter()
        .all(|row| row.actor_id == f.supervisor_id && row.actor_type == "supervisor"));
    assert_eq!(
        query_i32(
            &db,
            "SELECT current_bird_count AS id FROM batches WHERE batch_id=$1",
            vec![f.batch_id.into()]
        )
        .await,
        97
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn credit_limit_serializes_different_batches_and_audits_only_approved_sales() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;
    let a = create_fixture(&db, "live", Some(OrderStatus::WeightEntered), false).await;
    let b = create_fixture(&db, "live", None, false).await;
    exec_sql(
        &db,
        "UPDATE app_traders SET credit_limit=100 WHERE id=$1",
        vec![a.app_trader_id.into()],
    )
    .await;
    let sale = || CreateBatchSale {
        item_code: "DC101".into(),
        batch_id: b.batch_id,
        trader_id: a.legacy_trader_id,
        avg_weight: dec("10"),
        rate: dec("10"),
        quantity: dec("5"),
        payment_type: PaymentType::Receivable,
        created_by: 999,
        app_trader_id: Some(a.app_trader_id),
        sale_date: Utc::now().date_naive(),
    };
    let close = || {
        close_order_handler(
            State(db.clone()),
            Path(a.order_id.unwrap()),
            Extension(a.supervisor_id.to_string()),
            Extension(UserRole::Supervisor),
            Json(close_payload("10", 5, "10")),
        )
    };
    let direct = || {
        create_batch_sale(
            State(db.clone()),
            Extension(b.supervisor_id.to_string()),
            Json(sale()),
        )
    };
    // Require both writers to reach the trader lock before releasing it.
    let blocker = db.begin().await.unwrap();
    blocker
        .query_one(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT id FROM app_traders WHERE id=$1 FOR NO KEY UPDATE",
            [a.app_trader_id.into()],
        ))
        .await
        .unwrap();
    let release = async {
        wait_for_lock_waiters(&db, 2).await;
        blocker.commit().await.unwrap();
    };
    let (x, y, _) = tokio::join!(close(), direct(), release);
    assert_ne!(x.is_ok(), y.is_ok());
    let order_won = x.is_ok();
    assert_eq!(x.err().or(y.err()), Some(StatusCode::PAYMENT_REQUIRED));
    let mut legacy = sale();
    legacy.app_trader_id = None;
    assert_eq!(
        create_batch_sale(
            State(db.clone()),
            Extension(b.supervisor_id.to_string()),
            Json(legacy)
        )
        .await
        .unwrap_err(),
        StatusCode::CONFLICT
    );
    let admin = query_i32(
        &db,
        "UPDATE users SET role='admin' WHERE user_id=$1 RETURNING user_id AS id",
        vec![b.supervisor_id.into()],
    )
    .await;
    use super::credit_limit::Approval;
    let approval = |sale, reason: &str| Approval {
        sale,
        reason: reason.to_string(),
        expected_limit: dec("100"),
        expected_balance: dec("100"),
    };
    let approve_direct = |reason: &str| {
        super::batch_sales::approve_direct_sale(
            State(db.clone()),
            Extension(admin.to_string()),
            Json(approval(sale(), reason)),
        )
    };
    assert_eq!(
        approve_direct("   ").await.unwrap_err(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        super::batch_sales::approve_direct_sale(
            State(db.clone()),
            Extension(a.supervisor_id.to_string()),
            Json(approval(sale(), "Not an admin")),
        )
        .await
        .unwrap_err(),
        StatusCode::FORBIDDEN
    );
    if order_won {
        let _ = approve_direct("Approved shipment").await.unwrap();
    } else {
        let _ = super::supervisor_app::approve_close(
            State(db.clone()),
            Path(a.order_id.unwrap()),
            Extension(admin.to_string()),
            Extension(UserRole::Admin),
            Json(Approval {
                sale: close_payload("10", 5, "10"),
                reason: "Approved shipment".into(),
                expected_limit: dec("100"),
                expected_balance: dec("100"),
            }),
        )
        .await
        .unwrap();
    }
    let audit = audits_for(&db, a.order_id.unwrap()).await;
    assert_eq!(audit.len(), 4);
    assert_eq!(
        audit[2].actor_type,
        if order_won { "supervisor" } else { "admin" }
    );
    assert_eq!(
        audit[2].actor_id,
        if order_won { a.supervisor_id } else { admin }
    );
    assert_eq!(audit[3].new_value.as_deref(), Some("Reweighed"));
    let approvals = query_i32(
        &db,
        "SELECT count(*)::int AS id FROM credit_limit_overrides
         WHERE trader_id=$1 AND approved_by=$2 AND outstanding_before=100
         AND sale_amount=100 AND reason='Approved shipment'",
        vec![a.app_trader_id.into(), admin.into()],
    )
    .await;
    assert_eq!(approvals, 1);
    assert_eq!(
        approve_direct("Stale approval").await.unwrap_err(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        query_i32(
            &db,
            "SELECT count(*)::int AS id FROM batch_sales WHERE app_trader_id=$1",
            vec![a.app_trader_id.into()]
        )
        .await,
        2
    );
}

fn reject_payload(reason: &str) -> RejectOrderPayload {
    RejectOrderPayload {
        reason: reason.to_string(),
    }
}

fn weight_payload(weight: &str, birds: i32) -> WeightPayload {
    WeightPayload {
        actual_weight: dec(weight),
        actual_birds: birds,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_sale_and_supervisor_close_cannot_oversell_without_summary() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;
    let f = create_fixture(&db, "live", Some(OrderStatus::WeightEntered), false).await;
    let order_id = f.order_id.unwrap();
    let before = account_balance(&db, 110).await;
    let (a, b) = (db.clone(), db.clone());
    let (direct, close) = run_blocked(
        &db,
        f.batch_id,
        async move {
            create_batch_sale(
                State(a),
                Extension(f.supervisor_id.to_string()),
                Json(CreateBatchSale {
                    item_code: "DC101".into(),
                    batch_id: f.batch_id,
                    trader_id: f.legacy_trader_id,
                    avg_weight: dec("110"),
                    rate: dec("10"),
                    quantity: dec("60.00"),
                    payment_type: PaymentType::Receivable,
                    created_by: f.supervisor_id,
                    app_trader_id: Some(f.app_trader_id),
                    sale_date: Utc::now().date_naive(),
                }),
            )
            .await
        },
        async move {
            close_order_handler(
                State(b),
                Path(order_id),
                Extension(f.supervisor_id.to_string()),
                Extension(UserRole::Supervisor),
                Json(close_payload("110", 60, "10")),
            )
            .await
        },
    )
    .await;
    assert_ne!(direct.is_ok(), close.is_ok());
    assert_eq!(direct.err().or(close.err()), Some(StatusCode::CONFLICT));
    assert_eq!(account_balance(&db, 110).await - before, dec("1100"));
    assert_eq!(
        query_i32(
            &db,
            "SELECT current_bird_count AS id FROM batches WHERE batch_id=$1",
            vec![f.batch_id.into()]
        )
        .await,
        40
    );
    assert_eq!(query_i32(&db, "SELECT count(*)::integer AS id FROM batch_bird_movements WHERE batch_id=$1 AND movement_type='sale'", vec![f.batch_id.into()]).await, 1);
    assert_eq!(
        query_i32(
            &db,
            "SELECT count(*)::integer AS id FROM batch_sales WHERE batch_id=$1",
            vec![f.batch_id.into()]
        )
        .await,
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_close_posts_financials_once_and_links_order() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;

    let fixture = create_fixture(&db, "live", Some(OrderStatus::WeightEntered), true).await;
    let order_id = fixture.order_id.expect("order");
    let baseline_cash = account_balance(&db, 101).await;
    let baseline_receivable = account_balance(&db, 110).await;
    let baseline_revenue = account_balance(&db, 108).await;
    let baseline_summary = summary_state(&db, fixture).await;

    let db1 = db.clone();
    let db2 = db.clone();
    let actor1 = fixture.supervisor_id.to_string();
    let actor2 = fixture.supervisor_id.to_string();
    let batch_id = fixture.batch_id;

    let (first, second) = run_blocked(
        &db,
        batch_id,
        async move {
            close_order_handler(
                State(db1),
                Path(order_id),
                Extension(actor1),
                Extension(UserRole::Supervisor),
                Json(close_payload("10.00", 5, "20.00")),
            )
            .await
        },
        async move {
            close_order_handler(
                State(db2),
                Path(order_id),
                Extension(actor2),
                Extension(UserRole::Supervisor),
                Json(close_payload("12.00", 3, "15.00")),
            )
            .await
        },
    )
    .await;

    let first_ok = first.is_ok();
    let second_ok = second.is_ok();
    assert_ne!(first_ok, second_ok, "exactly one close must commit");
    let loser = if first_ok { &second } else { &first };
    assert_eq!(
        loser.as_ref().err().copied(),
        Some(StatusCode::CONFLICT),
        "losing close must return 409"
    );

    let (expected_weight, expected_birds, expected_rate, expected_total) = if first_ok {
        (dec("10.00"), 5, dec("20.00"), dec("200.00"))
    } else {
        (dec("12.00"), 3, dec("15.00"), dec("180.00"))
    };
    let winner = if first_ok { &first } else { &second };
    let winner_json = winner.as_ref().expect("winner response");
    assert_eq!(winner_json.status, "CONFIRMED");
    assert_eq!(winner_json.total_amount, Some(expected_total));

    let order = orders::Entity::find_by_id(order_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.status, OrderStatus::Confirmed);
    assert_eq!(order.actual_weight, Some(expected_weight));
    assert_eq!(order.actual_birds, Some(expected_birds));
    assert_eq!(order.entry_rate, Some(expected_rate));
    assert_eq!(order.total_amount, Some(expected_total));
    assert!(order.confirmed_at.is_some());

    let sales = batch_sales::Entity::find()
        .filter(batch_sales::Column::OrderId.eq(Some(order_id)))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(sales.len(), 1, "one order closure creates one linked sale");
    let sale = &sales[0];
    assert_eq!(sale.order_id, Some(order_id));
    assert_eq!(sale.batch_id, fixture.batch_id);
    assert_eq!(sale.trader_id, fixture.legacy_trader_id);
    assert_eq!(sale.quantity, Decimal::from(expected_birds));
    assert_eq!(sale.rate, expected_rate);
    assert_eq!(sale.value, expected_total);
    assert_eq!(sale.payment_type, PaymentType::Receivable);
    assert_eq!(sale.app_trader_id, Some(fixture.app_trader_id));

    let entries = ledger_entries::Entity::find()
        .filter(ledger_entries::Column::ReferenceTable.eq(Some("batch_sales".to_string())))
        .filter(ledger_entries::Column::ReferenceId.eq(Some(sale.id)))
        .order_by_asc(ledger_entries::Column::EntryId)
        .all(&db)
        .await
        .unwrap();
    assert_eq!(entries.len(), 2, "exactly one paired ledger posting");
    let mut entry_accounts: Vec<i32> = entries.iter().map(|entry| entry.account_id).collect();
    entry_accounts.sort_unstable();
    assert_eq!(entry_accounts, vec![108, 110]);
    let debit_entry = entries.iter().find(|entry| entry.debit.is_some()).unwrap();
    let credit_entry = entries.iter().find(|entry| entry.credit.is_some()).unwrap();
    assert_eq!(debit_entry.account_id, 110);
    assert_eq!(debit_entry.debit, Some(expected_total));
    assert_eq!(credit_entry.account_id, 108);
    assert_eq!(credit_entry.credit, Some(expected_total));
    let total_debit: Decimal = entries.iter().filter_map(|e| e.debit).sum();
    let total_credit: Decimal = entries.iter().filter_map(|e| e.credit).sum();
    assert_eq!(total_debit, expected_total);
    assert_eq!(total_credit, expected_total);
    assert_eq!(entries[0].txn_group_id, entries[1].txn_group_id);

    let (summary_revenue, summary_available) = summary_state(&db, fixture).await;
    assert_eq!(summary_revenue - baseline_summary.0, expected_total);
    assert_eq!(
        baseline_summary.1 - summary_available,
        expected_birds,
        "available count is decremented once"
    );

    assert_eq!(account_balance(&db, 101).await, baseline_cash);
    assert_eq!(
        account_balance(&db, 110).await - baseline_receivable,
        expected_total
    );
    assert_eq!(
        account_balance(&db, 108).await - baseline_revenue,
        expected_total
    );

    let audits = audits_for(&db, order_id).await;
    assert_eq!(audits.len(), 4, "no duplicate audits from the losing close");
    assert_eq!(audits[2].action, "measurements_corrected");
    assert_eq!(audits[3].action, "correction_reason");
    assert_eq!(audits[0].action, "rate_set");
    assert_eq!(audits[0].field_changed.as_deref(), Some("entry_rate"));
    assert_eq!(audits[0].old_value, None);
    assert_eq!(audits[1].action, "order_closed");
    assert_eq!(audits[1].old_value.as_deref(), Some("WEIGHT_ENTERED"));
    assert_eq!(audits[1].new_value.as_deref(), Some("CONFIRMED"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn competing_close_and_reject_leave_consistent_financials() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;

    let fixture = create_fixture(&db, "live", Some(OrderStatus::WeightEntered), true).await;
    let order_id = fixture.order_id.expect("order");
    let baseline_cash = account_balance(&db, 101).await;
    let baseline_receivable = account_balance(&db, 110).await;
    let baseline_revenue = account_balance(&db, 108).await;
    let baseline_summary = summary_state(&db, fixture).await;

    let db1 = db.clone();
    let db2 = db.clone();
    let actor = fixture.supervisor_id.to_string();
    let actor2 = actor.clone();
    let batch_id = fixture.batch_id;

    let (close_result, reject_result) = run_blocked(
        &db,
        batch_id,
        async move {
            close_order_handler(
                State(db1),
                Path(order_id),
                Extension(actor),
                Extension(UserRole::Supervisor),
                Json(close_payload("9.00", 3, "10.00")),
            )
            .await
        },
        async move {
            reject_order_handler(
                State(db2),
                Path(order_id),
                Extension(actor2),
                Json(reject_payload("quality issue")),
            )
            .await
        },
    )
    .await;

    let close_ok = close_result.is_ok();
    let reject_ok = reject_result.is_ok();
    assert_ne!(close_ok, reject_ok);
    let order = orders::Entity::find_by_id(order_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let sales = batch_sales::Entity::find()
        .filter(batch_sales::Column::OrderId.eq(Some(order_id)))
        .all(&db)
        .await
        .unwrap();
    let (summary_revenue, summary_available) = summary_state(&db, fixture).await;
    let cash_delta = account_balance(&db, 101).await - baseline_cash;
    let receivable_delta = account_balance(&db, 110).await - baseline_receivable;
    let revenue_delta = account_balance(&db, 108).await - baseline_revenue;
    let audits = audits_for(&db, order_id).await;

    if close_ok {
        assert_eq!(reject_result.err(), Some(StatusCode::CONFLICT));
        assert_eq!(order.status, OrderStatus::Confirmed);
        assert!(order.rejected_at.is_none());
        assert_eq!(sales.len(), 1);
        assert_eq!(sales[0].value, dec("90.00"));
        assert_eq!(sales[0].payment_type, PaymentType::Receivable);
        assert_eq!(summary_revenue - baseline_summary.0, dec("90.00"));
        assert_eq!(baseline_summary.1 - summary_available, 3);
        assert_eq!(cash_delta, Decimal::ZERO);
        assert_eq!(receivable_delta, dec("90.00"));
        assert_eq!(revenue_delta, dec("90.00"));
        assert_eq!(audits.len(), 4);
        assert_eq!(audits[2].action, "measurements_corrected");
        assert_eq!(audits[3].action, "correction_reason");
    } else {
        assert_eq!(close_result.err(), Some(StatusCode::CONFLICT));
        assert_eq!(order.status, OrderStatus::RejectedBySupervisor);
        assert_eq!(order.rejection_reason.as_deref(), Some("quality issue"));
        assert!(order.rejected_at.is_some());
        assert!(sales.is_empty(), "losing close must not leave a sale");
        assert_eq!(summary_revenue, baseline_summary.0);
        assert_eq!(summary_available, baseline_summary.1);
        assert_eq!(cash_delta, Decimal::ZERO);
        assert_eq!(receivable_delta, Decimal::ZERO);
        assert_eq!(revenue_delta, Decimal::ZERO);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "order_rejected");
        assert_eq!(audits[0].old_value.as_deref(), Some("WEIGHT_ENTERED"));
        assert_eq!(
            audits[0].new_value.as_deref(),
            Some("REJECTED_BY_SUPERVISOR")
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn competing_close_and_clear_weight_are_mutually_exclusive() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;

    let fixture = create_fixture(&db, "live", Some(OrderStatus::WeightEntered), true).await;
    let order_id = fixture.order_id.expect("order");
    let baseline_cash = account_balance(&db, 101).await;
    let baseline_receivable = account_balance(&db, 110).await;
    let baseline_revenue = account_balance(&db, 108).await;
    let baseline_summary = summary_state(&db, fixture).await;

    let db1 = db.clone();
    let db2 = db.clone();
    let actor = fixture.supervisor_id.to_string();
    let actor2 = actor.clone();
    let batch_id = fixture.batch_id;

    let (close_result, clear_result) = run_blocked(
        &db,
        batch_id,
        async move {
            close_order_handler(
                State(db1),
                Path(order_id),
                Extension(actor),
                Extension(UserRole::Supervisor),
                Json(close_payload("8.00", 2, "25.00")),
            )
            .await
        },
        async move {
            clear_weight_handler(
                State(db2),
                Path(order_id),
                Extension(actor2),
                Query(ClearWeightQuery {
                    confirm_expired: false,
                }),
            )
            .await
        },
    )
    .await;

    let close_ok = close_result.is_ok();
    let clear_ok = clear_result.is_ok();
    assert_ne!(close_ok, clear_ok);
    let order = orders::Entity::find_by_id(order_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let sales = batch_sales::Entity::find()
        .filter(batch_sales::Column::OrderId.eq(Some(order_id)))
        .all(&db)
        .await
        .unwrap();
    let audits = audits_for(&db, order_id).await;

    if close_ok {
        assert_eq!(clear_result.err(), Some(StatusCode::CONFLICT));
        assert_eq!(order.status, OrderStatus::Confirmed);
        assert_eq!(sales.len(), 1);
        assert_eq!(audits.len(), 4);
        assert_eq!(audits[2].action, "measurements_corrected");
        assert_eq!(audits[3].action, "correction_reason");
        assert_eq!(audits[0].action, "rate_set");
        assert_eq!(audits[1].action, "order_closed");
        assert_eq!(
            summary_state(&db, fixture).await.0 - baseline_summary.0,
            dec("200.00")
        );
        assert_eq!(account_balance(&db, 101).await, baseline_cash);
        assert_eq!(
            account_balance(&db, 110).await - baseline_receivable,
            dec("200.00")
        );
        assert_eq!(
            account_balance(&db, 108).await - baseline_revenue,
            dec("200.00")
        );
    } else {
        assert_eq!(close_result.err(), Some(StatusCode::CONFLICT));
        assert_eq!(order.status, OrderStatus::Pending);
        assert_eq!(order.actual_weight, None);
        assert_eq!(order.actual_birds, None);
        assert!(order.weight_entered_at.is_none());
        assert!(sales.is_empty());
        assert_eq!(audits.len(), 2);
        assert_eq!(audits[0].action, "weight_cleared");
        assert_eq!(audits[1].action, "birds_cleared");
        assert_eq!(audits[0].old_value.as_deref(), Some("5.00"));
        assert_eq!(audits[0].new_value, None);
        assert_eq!(summary_state(&db, fixture).await, baseline_summary);
        assert_eq!(account_balance(&db, 101).await, baseline_cash);
        assert_eq!(account_balance(&db, 110).await, baseline_receivable);
        assert_eq!(account_balance(&db, 108).await, baseline_revenue);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_weigh_and_trader_cancel_have_one_winner() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;

    let fixture = create_fixture(&db, "live", Some(OrderStatus::Pending), false).await;
    let order_id = fixture.order_id.expect("order");
    let db1 = db.clone();
    let db2 = db.clone();
    let supervisor = fixture.supervisor_id.to_string();
    let trader = fixture.app_trader_id.to_string();
    let batch_id = fixture.batch_id;

    let (weigh_result, cancel_result) = run_blocked(
        &db,
        batch_id,
        async move {
            enter_weight_handler(
                State(db1),
                Path(order_id),
                Extension(supervisor),
                Json(weight_payload("11.00", 4)),
            )
            .await
        },
        async move { cancel_order_handler(State(db2), Extension(trader), Path(order_id)).await },
    )
    .await;

    let weigh_ok = weigh_result.is_ok();
    let cancel_ok = cancel_result.is_ok();
    assert_ne!(weigh_ok, cancel_ok);
    let order = orders::Entity::find_by_id(order_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let audits = audits_for(&db, order_id).await;

    if weigh_ok {
        assert_eq!(cancel_result.err(), Some(StatusCode::CONFLICT));
        assert_eq!(order.status, OrderStatus::WeightEntered);
        assert_eq!(order.actual_weight, Some(dec("11.00")));
        assert_eq!(order.actual_birds, Some(4));
        assert!(order.weight_entered_at.is_some());
        assert!(order.cancelled_at.is_none());
        assert_eq!(audits.len(), 2);
        assert_eq!(audits[0].action, "weight_entered");
        assert_eq!(audits[0].new_value.as_deref(), Some("11.00"));
        assert_eq!(audits[1].action, "birds_entered");
        assert_eq!(audits[1].new_value.as_deref(), Some("4"));
    } else {
        assert_eq!(weigh_result.err(), Some(StatusCode::CONFLICT));
        assert_eq!(order.status, OrderStatus::CancelledByTrader);
        assert!(order.cancelled_at.is_some());
        assert_eq!(order.actual_weight, None);
        assert_eq!(order.actual_birds, None);
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].action, "status_change");
        assert_eq!(audits[0].actor_type, "trader");
        assert_eq!(audits[0].actor_id, fixture.app_trader_id);
        assert_eq!(audits[0].old_value.as_deref(), Some("PENDING"));
        assert_eq!(audits[0].new_value.as_deref(), Some("CANCELLED_BY_TRADER"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn trader_cancel_keeps_ownership_check_and_rejects_other_traders() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;

    let fixture = create_fixture(&db, "live", Some(OrderStatus::Pending), false).await;
    let order_id = fixture.order_id.expect("order");
    let other_trader_id = query_i32(
        &db,
        "INSERT INTO app_traders (email, name, phone, password_hash, linked_trader_id) \
         VALUES ($1, $2, $3, 'test-hash', $4) RETURNING id AS id",
        vec![
            format!("other-{}@example.test", unique_token()).into(),
            "Other Trader".into(),
            unique_phone().into(),
            fixture.legacy_trader_id.into(),
        ],
    )
    .await;

    let denied = cancel_order_handler(
        State(db.clone()),
        Extension(other_trader_id.to_string()),
        Path(order_id),
    )
    .await;
    assert_eq!(denied.err(), Some(StatusCode::NOT_FOUND));

    let unchanged = orders::Entity::find_by_id(order_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unchanged.status, OrderStatus::Pending);
    assert!(audits_for(&db, order_id).await.is_empty());

    let allowed = cancel_order_handler(
        State(db.clone()),
        Extension(fixture.app_trader_id.to_string()),
        Path(order_id),
    )
    .await;
    assert!(allowed.is_ok());
    let cancelled = orders::Entity::find_by_id(order_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancelled.status, OrderStatus::CancelledByTrader);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_batch_close_expires_each_pending_order_once() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;

    let fixture = create_fixture(&db, "live", Some(OrderStatus::WeightEntered), false).await;
    let weight_order = fixture.order_id.expect("weight order");
    let pending_one = add_order(&db, &fixture, OrderStatus::Pending).await;
    let pending_two = add_order(&db, &fixture, OrderStatus::Pending).await;
    let batch_id = fixture.batch_id;

    let db1 = db.clone();
    let db2 = db.clone();
    let (first, second) = run_blocked(
        &db,
        batch_id,
        async move { close_batch_handler(State(db1), Path(batch_id)).await },
        async move { close_batch_handler(State(db2), Path(batch_id)).await },
    )
    .await;

    let first_ok = first.is_ok();
    let second_ok = second.is_ok();
    assert_ne!(first_ok, second_ok, "only one batch close may commit");
    let loser = if first_ok { &second } else { &first };
    assert_eq!(loser.as_ref().err().copied(), Some(StatusCode::CONFLICT));

    let batch = batches::Entity::find_by_id(batch_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        batch.status,
        Some(entity::sea_orm_active_enums::BatchStatus::Closed)
    );
    assert!(batch.closed_at.is_some());

    for pending_id in [pending_one, pending_two] {
        let order = orders::Entity::find_by_id(pending_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order.status, OrderStatus::Expired);
        assert!(order.expired_at.is_some());
        let audits = audits_for(&db, pending_id).await;
        assert_eq!(audits.len(), 1, "expiry audit must not be duplicated");
        assert_eq!(audits[0].actor_type, "system");
        assert_eq!(audits[0].actor_id, 0);
        assert_eq!(audits[0].action, "status_change");
        assert_eq!(audits[0].old_value.as_deref(), Some("PENDING"));
        assert_eq!(audits[0].new_value.as_deref(), Some("EXPIRED"));
    }

    let still_weighted = orders::Entity::find_by_id(weight_order)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(still_weighted.status, OrderStatus::WeightEntered);
    assert!(still_weighted.expired_at.is_none());
    assert!(audits_for(&db, weight_order).await.is_empty());

    let pending_count = orders::Entity::find()
        .filter(orders::Column::BatchId.eq(batch_id))
        .filter(orders::Column::Status.eq(OrderStatus::Pending))
        .count(&db)
        .await
        .unwrap();
    assert_eq!(pending_count, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_batch_close_and_weigh_serialize_cleanly() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;

    let fixture = create_fixture(&db, "live", Some(OrderStatus::Pending), false).await;
    let order_id = fixture.order_id.expect("order");
    let batch_id = fixture.batch_id;
    let db1 = db.clone();
    let db2 = db.clone();
    let supervisor = fixture.supervisor_id.to_string();

    let (close_result, weigh_result) = run_blocked(
        &db,
        batch_id,
        async move { close_batch_handler(State(db1), Path(batch_id)).await },
        async move {
            enter_weight_handler(
                State(db2),
                Path(order_id),
                Extension(supervisor),
                Json(weight_payload("9.00", 3)),
            )
            .await
        },
    )
    .await;

    assert!(close_result.is_ok(), "batch close itself must succeed");
    let batch = batches::Entity::find_by_id(batch_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        batch.status,
        Some(entity::sea_orm_active_enums::BatchStatus::Closed)
    );

    let order = orders::Entity::find_by_id(order_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let audits = audits_for(&db, order_id).await;
    if weigh_result.is_ok() {
        assert_eq!(order.status, OrderStatus::WeightEntered);
        assert_eq!(order.actual_weight, Some(dec("9.00")));
        assert!(order.expired_at.is_none());
        assert_eq!(audits.len(), 2);
        assert_eq!(audits[0].action, "weight_entered");
        assert_eq!(audits[1].action, "birds_entered");
    } else {
        assert_eq!(weigh_result.err(), Some(StatusCode::CONFLICT));
        assert_eq!(order.status, OrderStatus::Expired);
        assert_eq!(order.actual_weight, None);
        assert!(order.expired_at.is_some());
        assert_eq!(audits.len(), 1);
        assert_eq!(audits[0].actor_type, "system");
        assert_eq!(audits[0].new_value.as_deref(), Some("EXPIRED"));
    }

    let pending_count = orders::Entity::find()
        .filter(orders::Column::BatchId.eq(batch_id))
        .filter(orders::Column::Status.eq(OrderStatus::Pending))
        .count(&db)
        .await
        .unwrap();
    assert_eq!(pending_count, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn batch_close_and_clear_weight_never_leave_pending_on_closed_batch() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;

    let fixture = create_fixture(&db, "live", Some(OrderStatus::WeightEntered), false).await;
    let order_id = fixture.order_id.expect("order");
    let batch_id = fixture.batch_id;
    let db1 = db.clone();
    let db2 = db.clone();
    let supervisor = fixture.supervisor_id.to_string();

    let (close_result, clear_result) = run_blocked(
        &db,
        batch_id,
        async move { close_batch_handler(State(db1), Path(batch_id)).await },
        async move {
            clear_weight_handler(
                State(db2),
                Path(order_id),
                Extension(supervisor),
                Query(ClearWeightQuery {
                    confirm_expired: false,
                }),
            )
            .await
        },
    )
    .await;

    assert!(close_result.is_ok());
    let batch = batches::Entity::find_by_id(batch_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        batch.status,
        Some(entity::sea_orm_active_enums::BatchStatus::Closed)
    );

    let order = orders::Entity::find_by_id(order_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    let audits = audits_for(&db, order_id).await;
    if clear_result.is_ok() {
        assert_eq!(order.status, OrderStatus::Expired);
        assert!(order.expired_at.is_some());
        assert_eq!(audits.len(), 3);
        assert_eq!(audits[0].action, "weight_cleared");
        assert_eq!(audits[1].action, "birds_cleared");
        assert_eq!(audits[2].actor_type, "system");
        assert_eq!(audits[2].new_value.as_deref(), Some("EXPIRED"));
    } else {
        assert_eq!(clear_result.err(), Some(StatusCode::CONFLICT));
        assert_eq!(order.status, OrderStatus::WeightEntered);
        assert!(order.expired_at.is_none());
        assert!(audits.is_empty(), "losing clear must not write an audit");
    }

    let pending_count = orders::Entity::find()
        .filter(orders::Column::BatchId.eq(batch_id))
        .filter(orders::Column::Status.eq(OrderStatus::Pending))
        .count(&db)
        .await
        .unwrap();
    assert_eq!(pending_count, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn booking_shared_lock_and_batch_close_never_leave_pending_on_closed() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;

    let fixture = create_fixture(&db, "live", None, false).await;
    let batch_id = fixture.batch_id;
    let db1 = db.clone();
    let db2 = db.clone();
    let trader = fixture.app_trader_id.to_string();
    let payload = CreateOrderPayload {
        batch_id,
        timeslot_id: fixture.timeslot_id,
        requested_weight: dec("10.00"),
    };

    let (booking_result, close_result) = run_blocked(
        &db,
        batch_id,
        async move { create_order_handler(State(db1), Extension(trader), Json(payload)).await },
        async move { close_batch_handler(State(db2), Path(batch_id)).await },
    )
    .await;

    assert!(close_result.is_ok());
    let batch = batches::Entity::find_by_id(batch_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        batch.status,
        Some(entity::sea_orm_active_enums::BatchStatus::Closed)
    );

    let created_orders = orders::Entity::find()
        .filter(orders::Column::BatchId.eq(batch_id))
        .all(&db)
        .await
        .unwrap();
    match booking_result {
        Ok(_) => {
            assert_eq!(created_orders.len(), 1);
            assert_eq!(created_orders[0].status, OrderStatus::Expired);
            assert!(created_orders[0].expired_at.is_some());
            let audits = audits_for(&db, created_orders[0].order_id).await;
            assert_eq!(audits.len(), 2, "order_created plus single expiry audit");
            assert_eq!(audits[0].action, "order_created");
            assert_eq!(audits[1].actor_type, "system");
            assert_eq!(audits[1].action, "status_change");
            assert_eq!(audits[1].old_value.as_deref(), Some("PENDING"));
            assert_eq!(audits[1].new_value.as_deref(), Some("EXPIRED"));
        }
        Err(StatusCode::BAD_REQUEST) => {
            assert!(created_orders.is_empty());
        }
        Err(other) => panic!("unexpected booking error: {other:?}"),
    }

    let pending_count = orders::Entity::find()
        .filter(orders::Column::BatchId.eq(batch_id))
        .filter(orders::Column::Status.eq(OrderStatus::Pending))
        .count(&db)
        .await
        .unwrap();
    assert_eq!(pending_count, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_close_and_collection_keep_receivable_lock_order() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;

    let fixture = create_fixture(&db, "live", Some(OrderStatus::WeightEntered), true).await;
    let order_id = fixture.order_id.expect("order");
    let baseline_cash = account_balance(&db, 101).await;
    let baseline_receivable = account_balance(&db, 110).await;
    let baseline_revenue = account_balance(&db, 108).await;
    let baseline_summary = summary_state(&db, fixture).await;

    let db1 = db.clone();
    let db2 = db.clone();
    let supervisor = fixture.supervisor_id.to_string();
    let actor = supervisor.clone();
    let trader_id = fixture.app_trader_id;
    let legacy_trader_id = fixture.legacy_trader_id;

    // Close posts Dr 110 / Cr 108; collection posts Dr 101 / Cr 110. Both apply
    // atomic balance updates in ascending account-id order, sharing account 110.
    let (close_result, payment_result) = run_blocked_on_account(
        &db,
        110,
        async move {
            close_order_handler(
                State(db1),
                Path(order_id),
                Extension(supervisor),
                Extension(UserRole::Supervisor),
                Json(close_payload("10.00", 5, "20.00")),
            )
            .await
        },
        async move {
            create_trader_payment_handler(
                State(db2),
                Path(trader_id),
                Extension(actor),
                Extension(UserRole::Supervisor),
                Json(CreateTraderPaymentPayload {
                    idempotency_key: Some(uuid::Uuid::new_v4().to_string()),
                    amount: dec("50.00"),
                    payment_mode: "cash".to_string(),
                    screenshot_url: None,
                }),
            )
            .await
        },
    )
    .await;

    let closed = close_result.expect("close succeeds without deadlock");
    assert_eq!(closed.0.status, "CONFIRMED");
    let collection = payment_result
        .expect("collection succeeds without deadlock")
        .0;
    assert_eq!(collection.amount, dec("50.00"));
    assert_eq!(collection.entry_type, "payment");

    let order = orders::Entity::find_by_id(order_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.status, OrderStatus::Confirmed);
    assert_eq!(order.total_amount, Some(dec("200.00")));

    let sale = batch_sales::Entity::find()
        .filter(batch_sales::Column::OrderId.eq(Some(order_id)))
        .one(&db)
        .await
        .unwrap()
        .expect("linked sale");
    assert_eq!(sale.payment_type, PaymentType::Receivable);
    assert_eq!(sale.app_trader_id, Some(trader_id));
    assert_eq!(sale.value, dec("200.00"));

    let receipt = trader_payments::Entity::find()
        .filter(trader_payments::Column::TraderId.eq(legacy_trader_id))
        .one(&db)
        .await
        .unwrap()
        .expect("collection receipt");
    assert_eq!(receipt.amount, dec("50.00"));

    // Supervisor close derives the due from the confirmed order, so the only
    // app-ledger row is the collection payment itself.
    let app_entries = trader_ledger_entries::Entity::find()
        .filter(trader_ledger_entries::Column::TraderId.eq(trader_id))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(app_entries.len(), 1);
    assert_eq!(app_entries[0].entry_type, LedgerEntryType::Payment);
    assert_eq!(app_entries[0].amount, dec("50.00"));

    let sale_entries = ledger_entries::Entity::find()
        .filter(ledger_entries::Column::ReferenceTable.eq(Some("batch_sales".to_string())))
        .filter(ledger_entries::Column::ReferenceId.eq(Some(sale.id)))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(sale_entries.len(), 2);
    assert!(sale_entries
        .iter()
        .any(|e| e.account_id == 110 && e.debit == Some(dec("200.00"))));
    assert!(sale_entries
        .iter()
        .any(|e| e.account_id == 108 && e.credit == Some(dec("200.00"))));

    let collection_entries = ledger_entries::Entity::find()
        .filter(ledger_entries::Column::ReferenceTable.eq(Some("trader_payments".to_string())))
        .filter(ledger_entries::Column::ReferenceId.eq(Some(receipt.payment_id)))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(collection_entries.len(), 2);
    assert!(collection_entries
        .iter()
        .any(|e| e.account_id == 101 && e.debit == Some(dec("50.00"))));
    assert!(collection_entries
        .iter()
        .any(|e| e.account_id == 110 && e.credit == Some(dec("50.00"))));

    assert_eq!(
        account_balance(&db, 101).await - baseline_cash,
        dec("50.00")
    );
    assert_eq!(
        account_balance(&db, 110).await - baseline_receivable,
        dec("150.00"),
        "receivable increases by the credit sale and decreases by the collection"
    );
    assert_eq!(
        account_balance(&db, 108).await - baseline_revenue,
        dec("200.00")
    );
    let (summary_revenue, summary_available) = summary_state(&db, fixture).await;
    assert_eq!(summary_revenue - baseline_summary.0, dec("200.00"));
    assert_eq!(baseline_summary.1 - summary_available, 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn order_link_is_only_set_on_supervisor_close_and_is_unique() {
    let Some(db) = connect_test_db().await else {
        return;
    };
    let _guard = TEST_LOCK.lock().await;

    let fixture = create_fixture(&db, "live", Some(OrderStatus::WeightEntered), true).await;
    let order_id = fixture.order_id.expect("order");

    let direct_one = create_batch_sale(
        State(db.clone()),
        Extension(fixture.supervisor_id.to_string()),
        Json(CreateBatchSale {
            item_code: "DC101".to_string(),
            batch_id: fixture.batch_id,
            trader_id: fixture.legacy_trader_id,
            avg_weight: dec("2.00"),
            rate: dec("10.00"),
            quantity: dec("5.00"),
            payment_type: PaymentType::Receivable,
            created_by: fixture.supervisor_id,
            app_trader_id: Some(fixture.app_trader_id),
            sale_date: Utc::now().date_naive(),
        }),
    )
    .await
    .expect("direct receivable sale");
    assert_eq!(direct_one.order_id, None);

    let direct_two = create_batch_sale(
        State(db.clone()),
        Extension(fixture.supervisor_id.to_string()),
        Json(CreateBatchSale {
            item_code: "DC101".to_string(),
            batch_id: fixture.batch_id,
            trader_id: fixture.legacy_trader_id,
            avg_weight: dec("2.00"),
            rate: dec("10.00"),
            quantity: dec("4.00"),
            payment_type: PaymentType::Cash,
            created_by: fixture.supervisor_id,
            app_trader_id: None,
            sale_date: Utc::now().date_naive(),
        }),
    )
    .await
    .expect("direct cash sale");
    assert_eq!(direct_two.order_id, None);

    let historic_id = query_i32(
        &db,
        "INSERT INTO batch_sales \
         (item_code, batch_id, trader_id, avg_weight, rate, quantity, value, payment_type, \
          sale_date, order_id) \
         VALUES ('DC101', $1, $2, 2.00, 5.00, 1.00, 10.00, 'CASH', CURRENT_DATE, NULL) \
         RETURNING id AS id",
        vec![fixture.batch_id.into(), fixture.legacy_trader_id.into()],
    )
    .await;

    let closed = close_order_handler(
        State(db.clone()),
        Path(order_id),
        Extension(fixture.supervisor_id.to_string()),
        Extension(UserRole::Supervisor),
        Json(close_payload("10.00", 5, "20.00")),
    )
    .await;
    assert!(closed.is_ok(), "sequential supervisor close succeeds");

    let linked_sales = batch_sales::Entity::find()
        .filter(batch_sales::Column::OrderId.eq(Some(order_id)))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(linked_sales.len(), 1);
    assert_eq!(linked_sales[0].order_id, Some(order_id));
    assert_eq!(linked_sales[0].value, dec("200.00"));
    assert_eq!(linked_sales[0].payment_type, PaymentType::Receivable);
    assert_eq!(linked_sales[0].app_trader_id, Some(fixture.app_trader_id));
    // The direct receivable sale creates one manual app-ledger debit; supervisor
    // close derives the trader due from the confirmed order and adds none.
    let manual_debits = trader_ledger_entries::Entity::find()
        .filter(trader_ledger_entries::Column::TraderId.eq(fixture.app_trader_id))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(manual_debits.len(), 1);
    assert_eq!(manual_debits[0].amount, dec("20.00"));

    let all_sales = batch_sales::Entity::find()
        .filter(batch_sales::Column::BatchId.eq(fixture.batch_id))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(all_sales.len(), 4);
    let historic = batch_sales::Entity::find_by_id(historic_id)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(historic.order_id, None, "historic sales stay unlinked");
    for direct_id in [direct_one.id, direct_two.id] {
        let sale = batch_sales::Entity::find_by_id(direct_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sale.order_id, None, "direct sales stay unlinked");
    }

    let duplicate_link = db
        .execute(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO batch_sales \
             (item_code, batch_id, trader_id, avg_weight, rate, quantity, value, payment_type, \
              sale_date, order_id) \
             VALUES ('DC101', $1, $2, 1.00, 1.00, 1.00, 1.00, 'CASH', CURRENT_DATE, $3)",
            vec![
                fixture.batch_id.into(),
                fixture.legacy_trader_id.into(),
                order_id.into(),
            ],
        ))
        .await;
    let duplicate_err = duplicate_link.expect_err("duplicate order_id must be rejected");
    assert!(
        duplicate_err
            .to_string()
            .contains("uq_batch_sales_order_id"),
        "expected partial unique index violation, got: {duplicate_err}"
    );

    let bad_fk = db
        .execute(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO batch_sales \
             (item_code, batch_id, trader_id, avg_weight, rate, quantity, value, payment_type, \
              sale_date, order_id) \
             VALUES ('DC101', $1, $2, 1.00, 1.00, 1.00, 1.00, 'CASH', CURRENT_DATE, $3)",
            vec![
                fixture.batch_id.into(),
                fixture.legacy_trader_id.into(),
                i32::MAX.into(),
            ],
        ))
        .await;
    let fk_err = bad_fk.expect_err("unknown order_id must be rejected by FK");
    assert!(
        fk_err.to_string().contains("fk_batch_sales_order_id"),
        "expected order FK violation, got: {fk_err}"
    );

    // ON DELETE RESTRICT keeps a linked sale from losing its order linkage.
    let deletable_order = add_order(&db, &fixture, OrderStatus::Pending).await;
    query_i32(
        &db,
        "INSERT INTO batch_sales \
         (item_code, batch_id, trader_id, avg_weight, rate, quantity, value, payment_type, \
          sale_date, order_id) \
         VALUES ('DC101', $1, $2, 1.00, 1.00, 1.00, 1.00, 'CASH', CURRENT_DATE, $3) \
         RETURNING id AS id",
        vec![
            fixture.batch_id.into(),
            fixture.legacy_trader_id.into(),
            deletable_order.into(),
        ],
    )
    .await;
    let delete_err = db
        .execute(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM orders WHERE order_id = $1",
            vec![deletable_order.into()],
        ))
        .await
        .expect_err("deleting an order with a linked sale must be restricted");
    assert!(
        delete_err.to_string().contains("fk_batch_sales_order_id"),
        "expected linked-order delete restriction, got: {delete_err}"
    );
}
