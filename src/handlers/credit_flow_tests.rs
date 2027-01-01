use crate::handlers::supervisor_app::{close_order_handler, enter_weight_handler};
use crate::handlers::trader_ledger::{create_trader_payment_handler, trader_ledger_handler};
use crate::handlers::traders::create_trader_payment;
use crate::models::{
    CloseOrderPayload, CreateTraderPayment, CreateTraderPaymentPayload, WeightPayload,
};
use axum::extract::{Path, State};
use axum::Extension;
use chrono::NaiveDate;
use entity::sea_orm_active_enums::{LedgerEntryType, OrderStatus, PaymentType, UserRole};
use entity::{
    app_traders, audit_log, batch_sales, ledger_accounts, ledger_entries, orders,
    trader_ledger_entries, trader_payments,
};
use sea_orm::prelude::Decimal;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectOptions, ConnectionTrait, Database, DatabaseConnection,
    EntityTrait, QueryFilter, Set,
};
use std::str::FromStr;

const SCHEMA: &str = r#"
CREATE TABLE ledger_accounts (
    account_id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    account_type TEXT NOT NULL,
    current_balance REAL NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE ledger_entries (
    entry_id INTEGER PRIMARY KEY,
    account_id INTEGER NOT NULL,
    debit REAL,
    credit REAL,
    txn_date TEXT NOT NULL,
    reference_table TEXT,
    reference_id INTEGER,
    narration TEXT,
    txn_group_id TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    created_by INTEGER
);
CREATE TABLE traders (
    trader_id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    phone_number TEXT NOT NULL,
    address TEXT NOT NULL,
    bank_account_no TEXT NOT NULL,
    bank_name TEXT NOT NULL,
    ifsc_code TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE app_traders (
    id INTEGER PRIMARY KEY,
    email TEXT NOT NULL,
    name TEXT NOT NULL,
    phone TEXT NOT NULL,
    credit_limit REAL,
    credit_terms_days INTEGER,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    password_hash TEXT NOT NULL,
    linked_trader_id INTEGER
);
CREATE TABLE batches (
    batch_id INTEGER PRIMARY KEY,
    line_id INTEGER NOT NULL,
    supervisor_id INTEGER NOT NULL,
    farmer_id INTEGER NOT NULL,
    start_date TEXT NOT NULL,
    end_date TEXT NOT NULL,
    initial_bird_count INTEGER NOT NULL,
    current_bird_count INTEGER NOT NULL,
    status TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    avg_body_weight REAL,
    activated_at TEXT,
    closed_at TEXT,
    farm_id INTEGER,
    bird_ledger_opening_count INTEGER,
    bird_ledger_reconciled_at TEXT,
    bird_ledger_reconciled_by INTEGER
);
CREATE TABLE batch_bird_movements (
    movement_id INTEGER PRIMARY KEY,
    batch_id INTEGER NOT NULL,
    movement_type TEXT NOT NULL,
    qty_change INTEGER NOT NULL,
    balance_after INTEGER NOT NULL,
    movement_date TEXT NOT NULL,
    actor_id INTEGER,
    source_table TEXT NOT NULL,
    source_id INTEGER NOT NULL,
    reverses_movement_id INTEGER,
    notes TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    UNIQUE (source_table, source_id, movement_type)
);
CREATE TABLE timeslots (
    timeslot_id INTEGER PRIMARY KEY,
    batch_id INTEGER NOT NULL,
    slot_start TEXT NOT NULL,
    slot_end TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE farms (
    farm_id INTEGER PRIMARY KEY,
    farmer_id INTEGER NOT NULL,
    code TEXT NOT NULL,
    name TEXT NOT NULL,
    location TEXT,
    video_url TEXT,
    gmaps_url TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE users (
    user_id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    email TEXT NOT NULL,
    password TEXT NOT NULL,
    phone TEXT,
    role TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE orders (
    order_id INTEGER PRIMARY KEY,
    inquiry_number TEXT NOT NULL,
    trader_id INTEGER NOT NULL,
    batch_id INTEGER NOT NULL,
    timeslot_id INTEGER NOT NULL,
    requested_weight REAL NOT NULL,
    status TEXT NOT NULL,
    actual_weight REAL,
    actual_birds INTEGER,
    entry_rate REAL,
    total_amount REAL,
    rejection_reason TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    weight_entered_at TEXT,
    confirmed_at TEXT,
    cancelled_at TEXT,
    rejected_at TEXT,
    expired_at TEXT
);
CREATE TABLE batch_sales (
    id INTEGER PRIMARY KEY,
    item_code TEXT NOT NULL,
    batch_id INTEGER NOT NULL,
    trader_id INTEGER NOT NULL,
    avg_weight REAL NOT NULL,
    rate REAL NOT NULL,
    quantity REAL NOT NULL,
    value REAL NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    payment_type TEXT NOT NULL,
    sale_date TEXT NOT NULL,
    app_trader_id INTEGER,
    order_id INTEGER,
    sale_origin TEXT
);
CREATE UNIQUE INDEX uq_batch_sales_order_id
    ON batch_sales(order_id) WHERE order_id IS NOT NULL;
CREATE TABLE batch_closure_summary (
    id INTEGER PRIMARY KEY,
    batch_id INTEGER NOT NULL,
    start_date TEXT NOT NULL,
    end_date TEXT NOT NULL,
    initial_chicken_count INTEGER NOT NULL,
    available_chicken_count INTEGER NOT NULL,
    revenue REAL NOT NULL,
    gross_profit REAL NOT NULL
);
CREATE TABLE audit_log (
    audit_id INTEGER PRIMARY KEY,
    order_id INTEGER NOT NULL,
    actor_type TEXT NOT NULL,
    actor_id INTEGER NOT NULL,
    action TEXT NOT NULL,
    field_changed TEXT,
    old_value TEXT,
    new_value TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE trader_ledger_entries (
    id INTEGER PRIMARY KEY,
    trader_id INTEGER NOT NULL,
    order_id INTEGER,
    batch_sale_id INTEGER,
    type TEXT NOT NULL,
    amount REAL NOT NULL,
    payment_mode TEXT,
    screenshot_url TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE batch_sale_voids (
    void_id INTEGER PRIMARY KEY,
    sale_id INTEGER NOT NULL,
    reason TEXT NOT NULL,
    voided_by INTEGER NOT NULL,
    voided_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    txn_group_id TEXT NOT NULL
);
CREATE TABLE trader_payments (
    payment_id INTEGER PRIMARY KEY,
    trader_id INTEGER NOT NULL,
    amount REAL NOT NULL,
    payment_date TEXT NOT NULL,
    payment_mode TEXT,
    reference_number TEXT,
    notes TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    created_by INTEGER,
    txn_group_id TEXT
);
CREATE TABLE payment_idempotency_keys (
    id BLOB PRIMARY KEY,
    actor_id INTEGER NOT NULL,
    endpoint TEXT NOT NULL,
    idempotency_key BLOB NOT NULL,
    trader_id INTEGER NOT NULL,
    request_hash TEXT NOT NULL,
    response_status INTEGER NOT NULL DEFAULT 0,
    result_id INTEGER,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    completed_at TEXT
);
CREATE UNIQUE INDEX idx_payment_idempotency_unique
    ON payment_idempotency_keys (actor_id, endpoint, idempotency_key);
"#;

async fn test_db() -> DatabaseConnection {
    let mut opt = ConnectOptions::new("sqlite::memory:");
    opt.max_connections(1).sqlx_logging(false);
    let db = Database::connect(opt).await.expect("sqlite test db");
    for stmt in SCHEMA.split(';') {
        let stmt = stmt.trim();
        if !stmt.is_empty() {
            db.execute_unprepared(stmt).await.expect("create schema");
        }
    }
    db
}

async fn seed_base(db: &DatabaseConnection) {
    let sql = r#"
        INSERT INTO ledger_accounts (account_id, name, account_type, current_balance, created_at) VALUES
            (101, 'Cash', 'asset', 1000.00, '2027-01-01T00:00:00+00:00'),
            (113, 'Customer Advances', 'liability', 0, '2027-01-01T00:00:00+00:00'),
            (110, 'Receivable', 'asset', 500.00, '2027-01-01T00:00:00+00:00'),
            (108, 'Sales', 'revenue', 2000.00, '2027-01-01T00:00:00+00:00');
        INSERT INTO users (user_id, name, email, password, phone, role, created_at) VALUES
            (5, 'Supervisor', 'sup@test.local', 'hash', NULL, 'supervisor', '2027-01-01T00:00:00+00:00'),
            (42, 'Accountant', 'acct@test.local', 'hash', NULL, 'accountant', '2027-01-01T00:00:00+00:00');
        INSERT INTO traders (trader_id, name, phone_number, address, bank_account_no, bank_name, ifsc_code, created_at) VALUES
            (10, 'Legacy Trader', '9999999999', 'Addr', '123', 'Bank', 'IFSC', '2027-01-01T00:00:00+00:00');
        INSERT INTO app_traders (id, email, name, phone, credit_limit, credit_terms_days, created_at, password_hash, linked_trader_id) VALUES
            (1, 'trader1@test.local', 'App Trader', '8888888888', 50000.00, 7, '2027-01-01T00:00:00+00:00', 'hash', 10);
        INSERT INTO batches (batch_id, line_id, supervisor_id, farmer_id, start_date, end_date, initial_bird_count, current_bird_count, status, created_at, avg_body_weight, activated_at, closed_at, farm_id, bird_ledger_opening_count, bird_ledger_reconciled_at, bird_ledger_reconciled_by) VALUES
            (20, 1, 5, 1, '2027-01-01', '2027-01-07', 100, 100, 'live', '2027-01-01T00:00:00+00:00', 2.0, NULL, NULL, NULL, 100, '2027-01-01T00:00:00+00:00', 42);
        INSERT INTO timeslots (timeslot_id, batch_id, slot_start, slot_end, created_at) VALUES
            (30, 20, '09:00:00', '10:00:00', '2027-01-01T00:00:00+00:00');
        INSERT INTO orders (order_id, inquiry_number, trader_id, batch_id, timeslot_id, requested_weight, status, actual_weight, actual_birds, entry_rate, total_amount, rejection_reason, created_at, weight_entered_at, confirmed_at, cancelled_at, rejected_at, expired_at) VALUES
            (1, 'INQ-1', 1, 20, 30, 100.00, 'WEIGHT_ENTERED', 100.00, 10, 100.00, NULL, NULL, '2027-01-01T00:00:00+00:00', '2027-01-01T01:00:00+00:00', NULL, NULL, NULL, NULL);
    "#;
    for stmt in sql.split(';') {
        let stmt = stmt.trim();
        if !stmt.is_empty() {
            db.execute_unprepared(stmt).await.expect("seed base");
        }
    }
}

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

async fn balance(db: &DatabaseConnection, account_id: i32) -> Decimal {
    ledger_accounts::Entity::find_by_id(account_id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
        .current_balance
}

#[tokio::test]
async fn legacy_close_can_confirm_but_cannot_change_the_locked_measurements() {
    let db = test_db().await;
    seed_base(&db).await;
    let submit = |json: serde_json::Value| {
        close_order_handler(
            State(db.clone()),
            Path(1),
            Extension("5".into()),
            Extension(UserRole::Supervisor),
            axum::Json(serde_json::from_value(json).unwrap()),
        )
    };
    let original = serde_json::json!({"actual_weight": 100, "actual_birds": 10, "entry_rate": 10});
    for field in ["actual_weight", "actual_birds"] {
        let mut stale = original.clone();
        stale[field] = serde_json::json!(9);
        stale["correction_reason"] = serde_json::json!("Reweighed");
        assert_eq!(
            submit(stale).await.unwrap_err(),
            axum::http::StatusCode::CONFLICT
        );
    }
    let mut partial = original.clone();
    partial["expected_weight"] = serde_json::json!(100);
    assert_eq!(
        submit(partial).await.unwrap_err(),
        axum::http::StatusCode::BAD_REQUEST
    );
    assert!(audit_log::Entity::find().all(&db).await.unwrap().is_empty());
    assert_eq!(submit(original).await.unwrap().0.status, "CONFIRMED");
    assert_eq!(audit_log::Entity::find().all(&db).await.unwrap().len(), 2);
}

#[tokio::test]
async fn close_checks_originals_and_requires_a_reason_only_for_numeric_changes() {
    use axum::http::StatusCode;
    let db = test_db().await;
    seed_base(&db).await;
    let submit = |weight, birds, expected_weight, expected_birds, reason: Option<&str>| {
        close_order_handler(
            State(db.clone()),
            Path(1),
            Extension("5".into()),
            Extension(UserRole::Supervisor),
            axum::Json(CloseOrderPayload {
                actual_weight: dec(weight),
                actual_birds: birds,
                expected_weight: Some(dec(expected_weight)),
                expected_birds: Some(expected_birds),
                entry_rate: dec("10"),
                correction_reason: reason.map(str::to_owned),
            }),
        )
    };
    for (weight, birds, reason) in [("99", 10, None), ("100", 9, Some("  ")), ("99", 9, None)] {
        assert_eq!(
            submit(weight, birds, "100", 10, reason).await.unwrap_err(),
            StatusCode::BAD_REQUEST
        );
    }
    for (weight, birds) in [("99", 10), ("100", 9)] {
        assert_eq!(
            submit("98", 8, weight, birds, Some("Recheck"))
                .await
                .unwrap_err(),
            StatusCode::CONFLICT
        );
    }
    assert!(audit_log::Entity::find().all(&db).await.unwrap().is_empty());
    assert!(batch_sales::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    let _ = submit("100.000", 10, "100.0", 10, None).await.unwrap();
    let audit = audit_log::Entity::find().all(&db).await.unwrap();
    assert_eq!(audit.len(), 2);
    assert!(audit
        .iter()
        .all(|a| matches!(a.action.as_str(), "rate_set" | "order_closed")));
}

#[tokio::test]
async fn credit_exception_cannot_substitute_approval_for_correction_reason() {
    use axum::http::StatusCode;
    let db = test_db().await;
    seed_base(&db).await;
    let submit = |role| {
        super::supervisor_app::approve_close(
            State(db.clone()),
            Path(1),
            Extension("5".into()),
            Extension(role),
            axum::Json(super::credit_limit::Approval {
                sale: CloseOrderPayload {
                    expected_weight: Some(dec("100")),
                    expected_birds: Some(10),
                    actual_weight: dec("100"),
                    actual_birds: 9,
                    entry_rate: dec("600"),
                    correction_reason: None,
                },
                reason: "Credit extension approved".into(),
                expected_limit: dec("50000"),
                expected_balance: dec("0"),
            }),
        )
    };
    assert_eq!(
        submit(UserRole::Supervisor).await.unwrap_err(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        submit(UserRole::Admin).await.unwrap_err(),
        StatusCode::BAD_REQUEST
    );
    assert!(audit_log::Entity::find().all(&db).await.unwrap().is_empty());
    assert!(batch_sales::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn close_records_both_measurements_and_authenticated_admin_on_ordinary_close() {
    let db = test_db().await;
    seed_base(&db).await;
    db.execute_unprepared("UPDATE users SET role='admin' WHERE user_id=5")
        .await
        .unwrap();
    let result = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".into()),
        Extension(UserRole::Admin),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(10),
            actual_weight: dec("95.5"),
            actual_birds: 9,
            entry_rate: dec("10"),
            correction_reason: Some("  Scale and count checked  ".into()),
        }),
    )
    .await
    .unwrap();
    assert_eq!(result.0.total_amount, Some(dec("955")));
    let audit = audit_log::Entity::find().all(&db).await.unwrap();
    assert_eq!(audit.len(), 4);
    assert!(audit
        .iter()
        .all(|a| a.actor_id == 5 && a.actor_type == "admin"));
    let change = audit
        .iter()
        .find(|a| a.action == "measurements_corrected")
        .unwrap();
    assert_eq!(change.old_value.as_deref(), Some("100 kg, 10 birds"));
    assert_eq!(change.new_value.as_deref(), Some("95.5 kg, 9 birds"));
    let reason = audit
        .iter()
        .find(|a| a.action == "correction_reason")
        .unwrap();
    assert_eq!(reason.new_value.as_deref(), Some("Scale and count checked"));
}

#[tokio::test]
async fn both_sale_paths_store_total_kg_for_sales_and_fcr() {
    let db = test_db().await;
    seed_base(&db).await;
    db.execute_unprepared(
        "UPDATE batches SET initial_bird_count=602, current_bird_count=602,
         bird_ledger_opening_count=602 WHERE batch_id=20;
         UPDATE app_traders SET credit_limit=NULL WHERE id=1;",
    )
    .await
    .unwrap();

    let weight = dec("645.75");
    let rate = dec("109");
    let birds = 301;
    let _ = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".into()),
        Extension(UserRole::Supervisor),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(10),
            correction_reason: Some("Final weigh-in".into()),
            actual_weight: weight,
            actual_birds: birds,
            entry_rate: rate,
        }),
    )
    .await
    .unwrap();
    let _ = super::batch_sales::create_batch_sale(
        State(db.clone()),
        Extension("5".into()),
        axum::Json(crate::models::CreateBatchSale {
            item_code: "DC101".into(),
            batch_id: 20,
            trader_id: 10,
            app_trader_id: Some(1),
            quantity: Decimal::from(birds),
            avg_weight: weight,
            rate,
            payment_type: PaymentType::Receivable,
            created_by: 5,
            sale_date: NaiveDate::from_ymd_opt(2026, 12, 28).unwrap(),
        }),
    )
    .await
    .unwrap();

    let sales = batch_sales::Entity::find().all(&db).await.unwrap();
    assert_eq!(sales.len(), 2);
    assert!(sales.iter().any(|s| s.order_id == Some(1)));
    assert!(sales.iter().any(|s| s.order_id.is_none()));
    for sale in &sales {
        assert_eq!(sale.quantity, Decimal::from(birds));
        assert_eq!(sale.value, dec("70386.75"));
        assert_eq!(sale.avg_weight, weight);
    }
    let sold_kg: Decimal = sales.iter().map(|s| s.avg_weight).sum();
    assert_eq!(sold_kg, dec("1291.50"));
}

#[tokio::test]
async fn supervisor_close_posts_receivable_to_110_and_108_and_never_duplicates_due() {
    let db = test_db().await;
    seed_base(&db).await;

    let result = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".to_string()),
        Extension(UserRole::Supervisor),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(10),
            correction_reason: Some("Reweighed".into()),
            actual_weight: dec("100.50"),
            actual_birds: 10,
            entry_rate: dec("123.45"),
        }),
    )
    .await
    .expect("close succeeds");
    assert_eq!(result.0.status, "CONFIRMED");

    // 100.50 * 123.45 = 12406.725, rounded once to 2 dp.
    let expected = dec("12406.73");
    let order = orders::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.status, OrderStatus::Confirmed);
    assert_eq!(order.total_amount, Some(expected));

    let sales = batch_sales::Entity::find().all(&db).await.unwrap();
    assert_eq!(sales.len(), 1);
    assert_eq!(sales[0].payment_type, PaymentType::Receivable);
    assert_eq!(sales[0].trader_id, 10);
    assert_eq!(sales[0].app_trader_id, Some(1));
    assert_eq!(sales[0].order_id, Some(1));
    assert_eq!(sales[0].value, expected);

    let entries = ledger_entries::Entity::find().all(&db).await.unwrap();
    assert_eq!(entries.len(), 2);
    let debit = entries.iter().find(|e| e.debit.is_some()).unwrap();
    let credit = entries.iter().find(|e| e.credit.is_some()).unwrap();
    assert_eq!(debit.account_id, 110);
    assert_eq!(debit.debit, Some(expected));
    assert_eq!(debit.credit, None);
    assert_eq!(credit.account_id, 108);
    assert_eq!(credit.credit, Some(expected));
    assert_eq!(credit.debit, None);
    assert_eq!(debit.txn_group_id, credit.txn_group_id);
    assert_eq!(debit.reference_table.as_deref(), Some("batch_sales"));
    assert_eq!(debit.reference_id, Some(sales[0].id));
    assert_eq!(debit.created_by, Some(5));
    assert!(!entries.iter().any(|e| e.account_id == 101));

    assert_eq!(balance(&db, 110).await, dec("12906.73"));
    assert_eq!(balance(&db, 108).await, dec("14406.73"));
    assert_eq!(balance(&db, 101).await, dec("1000.00"));

    // Due comes once from the confirmed order; no manual trader ledger debit.
    let manual = trader_ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap();
    assert!(manual.is_empty());

    let ledger = trader_ledger_handler(
        State(db.clone()),
        Path(1),
        Extension("42".to_string()),
        Extension(UserRole::Accountant),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(ledger.total_debits, expected);
    assert_eq!(ledger.total_payments, Decimal::ZERO);
    assert_eq!(ledger.balance, expected);
    assert_eq!(ledger.entries.len(), 1);

    // A second sequential close is a status conflict (409), not a duplicate posting.
    let again = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".to_string()),
        Extension(UserRole::Supervisor),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(10),
            correction_reason: Some("Reweighed".into()),
            actual_weight: dec("100.50"),
            actual_birds: 10,
            entry_rate: dec("123.45"),
        }),
    )
    .await;
    assert_eq!(
        again.unwrap_err(),
        axum::http::StatusCode::CONFLICT,
        "closing an already CONFIRMED order must return 409"
    );
    assert_eq!(batch_sales::Entity::find().all(&db).await.unwrap().len(), 1);
    assert_eq!(
        ledger_entries::Entity::find().all(&db).await.unwrap().len(),
        2
    );
    assert_eq!(balance(&db, 110).await, dec("12906.73"));
    assert_eq!(balance(&db, 108).await, dec("14406.73"));
    assert_eq!(balance(&db, 101).await, dec("1000.00"));
}

#[tokio::test]
async fn supervisor_close_rolls_back_order_sale_and_journal_on_failure() {
    let db = test_db().await;
    seed_base(&db).await;
    // Make the receivable balance update fail after the order, sale, journal and
    // audit writes have already been executed inside the transaction.
    db.execute_unprepared("DELETE FROM ledger_accounts WHERE account_id = 110")
        .await
        .unwrap();

    let result = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".to_string()),
        Extension(UserRole::Supervisor),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(10),
            correction_reason: Some("Reweighed".into()),
            actual_weight: dec("50.00"),
            actual_birds: 5,
            entry_rate: dec("100.00"),
        }),
    )
    .await;
    assert_eq!(
        result.unwrap_err(),
        axum::http::StatusCode::INTERNAL_SERVER_ERROR
    );

    let order = orders::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.status, OrderStatus::WeightEntered);
    assert_eq!(order.actual_weight, Some(dec("100")));
    assert_eq!(order.actual_birds, Some(10));
    assert_eq!(order.total_amount, None);
    assert!(batch_sales::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(audit_log::Entity::find().all(&db).await.unwrap().is_empty());
    assert_eq!(balance(&db, 101).await, dec("1000.00"));
}

#[tokio::test]
async fn app_payment_permissions_and_subject_are_enforced_before_writes() {
    let db = test_db().await;
    seed_base(&db).await;
    let payload = || CreateTraderPaymentPayload {
        amount: dec("100.00"),
        payment_mode: "cash".to_string(),
        screenshot_url: None,
        idempotency_key: Some(uuid::Uuid::new_v4().to_string()),
    };

    for role in [UserRole::Admin, UserRole::Accountant, UserRole::Supervisor] {
        let denied = create_trader_payment_handler(
            State(db.clone()),
            Path(1),
            Extension("not-an-id".to_string()),
            Extension(role),
            axum::Json(payload()),
        )
        .await;
        assert!(denied.is_err());
        assert_eq!(denied.unwrap_err(), axum::http::StatusCode::UNAUTHORIZED);
    }

    let trader_denied = create_trader_payment_handler(
        State(db.clone()),
        Path(1),
        Extension("1".to_string()),
        Extension(UserRole::Trader),
        axum::Json(payload()),
    )
    .await;
    assert_eq!(
        trader_denied.unwrap_err(),
        axum::http::StatusCode::FORBIDDEN
    );

    assert!(trader_ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(trader_payments::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(balance(&db, 101).await, dec("1000.00"));
    assert_eq!(balance(&db, 110).await, dec("500.00"));
}

#[tokio::test]
async fn app_payments_allow_partial_and_full_collections_with_one_pooled_journal_each() {
    let db = test_db().await;
    seed_base(&db).await;

    db.execute_unprepared("UPDATE orders SET status='CONFIRMED', total_amount=500")
        .await
        .unwrap();
    let first = create_trader_payment_handler(
        State(db.clone()),
        Path(1),
        Extension("42".to_string()),
        Extension(UserRole::Accountant),
        axum::Json(CreateTraderPaymentPayload {
            amount: dec("300.00"),
            payment_mode: "cash".to_string(),
            screenshot_url: Some("https://proof/1".to_string()),
            idempotency_key: Some(uuid::Uuid::new_v4().to_string()),
        }),
    )
    .await
    .expect("partial payment")
    .0;
    assert_eq!(first.amount, dec("300.00"));
    assert_eq!(first.payment_mode.as_deref(), Some("cash"));

    let second = create_trader_payment_handler(
        State(db.clone()),
        Path(1),
        Extension("43".to_string()),
        Extension(UserRole::Supervisor),
        axum::Json(CreateTraderPaymentPayload {
            amount: dec("200.00"),
            payment_mode: "bank".to_string(),
            screenshot_url: None,
            idempotency_key: Some(uuid::Uuid::new_v4().to_string()),
        }),
    )
    .await
    .expect("final payment")
    .0;
    assert_eq!(second.amount, dec("200.00"));
    assert_eq!(second.payment_mode.as_deref(), Some("bank"));

    let app_entries = trader_ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap();
    assert_eq!(app_entries.len(), 2);
    assert!(app_entries
        .iter()
        .all(|e| e.entry_type == LedgerEntryType::Payment));
    assert_eq!(
        app_entries.iter().map(|e| e.amount).sum::<Decimal>(),
        dec("500.00")
    );

    let receipts = trader_payments::Entity::find()
        .filter(trader_payments::Column::TraderId.eq(10))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(receipts.len(), 2);
    let first_receipt = receipts.iter().find(|r| r.amount == dec("300.00")).unwrap();
    let second_receipt = receipts.iter().find(|r| r.amount == dec("200.00")).unwrap();
    assert_eq!(first_receipt.payment_mode.as_deref(), Some("cash"));
    assert_eq!(second_receipt.payment_mode.as_deref(), Some("bank"));
    assert_eq!(first_receipt.created_by, Some(42));
    assert_eq!(second_receipt.created_by, Some(43));
    assert_eq!(
        first_receipt.reference_number.as_deref(),
        Some(format!("app-ledger-{}", first.id.unwrap()).as_str())
    );
    assert_eq!(
        second_receipt.reference_number.as_deref(),
        Some(format!("app-ledger-{}", second.id.unwrap()).as_str())
    );

    let journal = ledger_entries::Entity::find().all(&db).await.unwrap();
    assert_eq!(journal.len(), 4);
    for receipt in [&first_receipt, &second_receipt] {
        let pair: Vec<_> = journal
            .iter()
            .filter(|e| {
                e.reference_table.as_deref() == Some("trader_payments")
                    && e.reference_id == Some(receipt.payment_id)
            })
            .collect();
        assert_eq!(pair.len(), 2);
        assert_eq!(pair[0].txn_group_id, pair[1].txn_group_id);
        let debit = pair.iter().find(|e| e.debit.is_some()).unwrap();
        let credit = pair.iter().find(|e| e.credit.is_some()).unwrap();
        assert_eq!(debit.account_id, 101);
        assert_eq!(debit.debit, Some(receipt.amount));
        assert_eq!(debit.credit, None);
        assert_eq!(credit.account_id, 110);
        assert_eq!(credit.credit, Some(receipt.amount));
        assert_eq!(credit.debit, None);
        let expected_actor = receipt.created_by.unwrap();
        assert_eq!(debit.created_by, Some(expected_actor));
        assert_eq!(credit.created_by, Some(expected_actor));
        assert_eq!(receipt.txn_group_id, Some(debit.txn_group_id));
    }

    assert_eq!(balance(&db, 101).await, dec("1500.00"));
    assert_eq!(balance(&db, 110).await, dec("0.00"));
    assert_eq!(balance(&db, 108).await, dec("2000.00"));

    // A 2-decimal-normalised amount lands identically in all three places.
    let rounded = create_trader_payment_handler(
        State(db.clone()),
        Path(1),
        Extension("42".to_string()),
        Extension(UserRole::Admin),
        axum::Json(CreateTraderPaymentPayload {
            amount: dec("10.005"),
            payment_mode: "cash".to_string(),
            screenshot_url: None,
            idempotency_key: Some(uuid::Uuid::new_v4().to_string()),
        }),
    )
    .await
    .expect("normalised payment")
    .0;
    assert_eq!(rounded.amount, dec("10.01"));
    assert_eq!(balance(&db, 101).await, dec("1510.01"));
    assert_eq!(balance(&db, 110).await, Decimal::ZERO);
    assert_eq!(balance(&db, 113).await, dec("10.01"));
}

#[tokio::test]
async fn app_payment_rolls_back_app_row_receipt_and_journal_if_receipt_write_fails() {
    let db = test_db().await;
    seed_base(&db).await;
    // Force failure after the app ledger row is inserted.
    db.execute_unprepared("DROP TABLE trader_payments")
        .await
        .unwrap();

    let result = create_trader_payment_handler(
        State(db.clone()),
        Path(1),
        Extension("42".to_string()),
        Extension(UserRole::Accountant),
        axum::Json(CreateTraderPaymentPayload {
            amount: dec("300.00"),
            payment_mode: "bank".to_string(),
            screenshot_url: None,
            idempotency_key: Some(uuid::Uuid::new_v4().to_string()),
        }),
    )
    .await;
    assert!(result.is_err());
    assert!(trader_ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(balance(&db, 101).await, dec("1000.00"));
    assert_eq!(balance(&db, 110).await, dec("500.00"));
}

#[tokio::test]
async fn legacy_web_receipt_uses_shared_posting_without_mirroring_into_app_ledger() {
    let db = test_db().await;
    seed_base(&db).await;

    let receipt = create_trader_payment(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateTraderPayment {
            trader_id: 10,
            amount: dec("125.00"),
            payment_date: NaiveDate::from_ymd_opt(2027, 1, 2).unwrap(),
            payment_mode: Some("cash".to_string()),
            reference_number: Some("WEB-1".to_string()),
            notes: None,
            created_by: 999,
            idempotency_key: Some(uuid::Uuid::new_v4().to_string()),
        }),
    )
    .await
    .expect("legacy receipt")
    .0;
    assert_eq!(receipt.trader_id, 10);
    assert_eq!(receipt.amount, dec("125.00"));
    assert_eq!(receipt.payment_mode.as_deref(), Some("cash"));
    assert_eq!(receipt.created_by, Some(42));

    let journal = ledger_entries::Entity::find().all(&db).await.unwrap();
    assert_eq!(journal.len(), 2);
    assert_eq!(
        journal
            .iter()
            .find(|e| e.debit.is_some())
            .unwrap()
            .account_id,
        101
    );
    assert_eq!(
        journal
            .iter()
            .find(|e| e.credit.is_some())
            .unwrap()
            .account_id,
        110
    );
    assert_eq!(balance(&db, 101).await, dec("1125.00"));
    assert_eq!(balance(&db, 110).await, dec("375.00"));

    // No blind mirror: linked app balance is not reduced by an unallocated legacy receipt.
    assert!(trader_ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn app_payment_requires_linked_legacy_trader() {
    let db = test_db().await;
    seed_base(&db).await;
    let mut app_trader: app_traders::ActiveModel = app_traders::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .unwrap()
        .into();
    app_trader.linked_trader_id = Set(None);
    app_trader.update(&db).await.unwrap();

    let result = create_trader_payment_handler(
        State(db.clone()),
        Path(1),
        Extension("42".to_string()),
        Extension(UserRole::Accountant),
        axum::Json(CreateTraderPaymentPayload {
            amount: dec("100.00"),
            payment_mode: "cash".to_string(),
            screenshot_url: None,
            idempotency_key: Some(uuid::Uuid::new_v4().to_string()),
        }),
    )
    .await;
    assert_eq!(result.unwrap_err(), axum::http::StatusCode::BAD_REQUEST);
    assert!(trader_ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(trader_payments::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn close_and_weigh_reject_measurements_with_more_than_two_meaningful_decimals() {
    let db = test_db().await;
    seed_base(&db).await;

    // More than 2 meaningful decimals in weight would be rounded by orders.numeric(12,2)
    // while batch_sales.avg_weight would use the unrounded value.
    let bad_weight = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".to_string()),
        Extension(UserRole::Supervisor),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(10),
            correction_reason: Some("Reweighed".into()),
            actual_weight: dec("100.505"),
            actual_birds: 10,
            entry_rate: dec("100.00"),
        }),
    )
    .await;
    assert_eq!(bad_weight.unwrap_err(), axum::http::StatusCode::BAD_REQUEST);

    // orders.entry_rate is numeric(12,2), whereas batch_sales.rate is unbounded.
    let bad_rate = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".to_string()),
        Extension(UserRole::Supervisor),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(10),
            correction_reason: Some("Reweighed".into()),
            actual_weight: dec("100.50"),
            actual_birds: 10,
            entry_rate: dec("100.005"),
        }),
    )
    .await;
    assert_eq!(bad_rate.unwrap_err(), axum::http::StatusCode::BAD_REQUEST);

    let bad_weigh = enter_weight_handler(
        State(db.clone()),
        Path(1),
        Extension("5".to_string()),
        axum::Json(WeightPayload {
            actual_weight: dec("100.505"),
            actual_birds: 10,
        }),
    )
    .await;
    assert_eq!(bad_weigh.unwrap_err(), axum::http::StatusCode::BAD_REQUEST);

    let order = orders::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.status, OrderStatus::WeightEntered);
    assert_eq!(order.total_amount, None);
    assert!(batch_sales::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(audit_log::Entity::find().all(&db).await.unwrap().is_empty());

    // Trailing zeroes are not meaningful decimals; the accepted values are the
    // same ones persisted to orders, batch_sales and the journal.
    let ok = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".to_string()),
        Extension(UserRole::Supervisor),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(10),
            correction_reason: Some("Reweighed".into()),
            actual_weight: dec("100.500"),
            actual_birds: 10,
            entry_rate: dec("123.450"),
        }),
    )
    .await
    .expect("trailing zeroes accepted");
    assert_eq!(ok.0.total_amount, Some(dec("12406.73")));

    let order = orders::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(order.actual_weight.unwrap(), dec("100.50"));
    assert_eq!(order.entry_rate.unwrap(), dec("123.45"));
    let sale = batch_sales::Entity::find().one(&db).await.unwrap().unwrap();
    assert_eq!(sale.rate, order.entry_rate.unwrap());
    assert_eq!(sale.value, order.total_amount.unwrap());
    let journal = ledger_entries::Entity::find().all(&db).await.unwrap();
    assert_eq!(journal.len(), 2);
    assert!(journal
        .iter()
        .all(|e| e.debit == Some(dec("12406.73")) || e.credit == Some(dec("12406.73"))));
}

const PG_SCHEMA: &str = r#"
CREATE TABLE orders(trader_id int,status text,total_amount numeric);
CREATE TYPE ledger_account_type AS ENUM ('asset', 'liability', 'equity', 'revenue', 'expense');
CREATE TYPE ledger_entry_type AS ENUM ('debit', 'payment');
CREATE TYPE payment_mode AS ENUM ('cash', 'bank');
CREATE TABLE ledger_accounts (
    account_id INTEGER PRIMARY KEY,
    name VARCHAR(150) NOT NULL,
    account_type ledger_account_type NOT NULL,
    current_balance NUMERIC(18,2) NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE traders (
    trader_id SERIAL PRIMARY KEY,
    name VARCHAR(100) NOT NULL,
    phone_number VARCHAR(15) NOT NULL,
    address TEXT NOT NULL,
    bank_account_no VARCHAR(100) NOT NULL,
    bank_name VARCHAR(100) NOT NULL,
    ifsc_code VARCHAR(20) NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE app_traders (
    id SERIAL PRIMARY KEY,
    email VARCHAR(255) NOT NULL,
    name VARCHAR(150) NOT NULL,
    phone VARCHAR(15) NOT NULL,
    credit_limit NUMERIC(18,2),
    credit_terms_days INTEGER,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    password_hash VARCHAR(255) NOT NULL,
    linked_trader_id INTEGER REFERENCES traders(trader_id)
);
CREATE TABLE trader_ledger_entries (
    id SERIAL PRIMARY KEY,
    trader_id INTEGER NOT NULL REFERENCES app_traders(id),
    order_id INTEGER,
    batch_sale_id INTEGER,
    type ledger_entry_type NOT NULL,
    amount NUMERIC(18,2) NOT NULL,
    payment_mode payment_mode,
    screenshot_url TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE trader_payments (
    payment_id SERIAL PRIMARY KEY,
    trader_id INTEGER NOT NULL REFERENCES traders(trader_id),
    amount NUMERIC(18,2) NOT NULL,
    payment_date DATE NOT NULL,
    payment_mode VARCHAR(50),
    reference_number VARCHAR(100),
    notes TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_by INTEGER,
    txn_group_id UUID
);
CREATE TABLE ledger_entries (
    entry_id SERIAL PRIMARY KEY,
    account_id INTEGER NOT NULL REFERENCES ledger_accounts(account_id),
    debit NUMERIC(18,2),
    credit NUMERIC(18,2),
    txn_date DATE NOT NULL,
    reference_table VARCHAR(100),
    reference_id INTEGER,
    narration TEXT,
    txn_group_id UUID NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    created_by INTEGER
);
CREATE TABLE payment_idempotency_keys (
    id UUID PRIMARY KEY,
    actor_id INTEGER NOT NULL,
    endpoint VARCHAR(100) NOT NULL,
    idempotency_key UUID NOT NULL,
    trader_id INTEGER NOT NULL,
    request_hash CHAR(64) NOT NULL,
    response_status INTEGER NOT NULL DEFAULT 0,
    result_id INTEGER,
    created_at TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    completed_at TIMESTAMPTZ,
    CONSTRAINT payment_idempotency_actor_endpoint_key_key UNIQUE (actor_id, endpoint, idempotency_key),
    CONSTRAINT payment_idempotency_key_not_nil CHECK (idempotency_key <> '00000000-0000-0000-0000-000000000000'::UUID),
    CONSTRAINT payment_idempotency_response_hash_len CHECK (char_length(request_hash) = 64),
    CONSTRAINT payment_idempotency_result_positive CHECK (result_id IS NULL OR result_id > 0)
);
CREATE INDEX idx_payment_idempotency_actor_trader_created
    ON payment_idempotency_keys (actor_id, trader_id, created_at);
"#;

pub(super) struct TempPostgres {
    dir: std::path::PathBuf,
}

impl Drop for TempPostgres {
    fn drop(&mut self) {
        let _ = std::process::Command::new("pg_ctl")
            .args([
                "-D",
                self.dir.to_str().unwrap_or_default(),
                "-m",
                "immediate",
                "stop",
            ])
            .output();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub(super) fn start_temp_postgres() -> Option<(String, TempPostgres)> {
    // Running initdb/postgres as root is refused by PostgreSQL.
    if let Ok(out) = std::process::Command::new("id").arg("-u").output() {
        if String::from_utf8_lossy(&out.stdout).trim() == "0" {
            return None;
        }
    }
    let version = match std::process::Command::new("pg_ctl")
        .arg("--version")
        .output()
    {
        Ok(out) if out.status.success() => out,
        Ok(_) => {
            eprintln!("pg_ctl --version failed");
            return None;
        }
        Err(e) => {
            eprintln!("pg_ctl unavailable: {e}");
            return None;
        }
    };
    let _ = version;

    let base = if std::path::Path::new("/tmp/opencode").is_dir() {
        std::path::PathBuf::from("/tmp/opencode")
    } else {
        std::env::temp_dir()
    };
    let dir = base.join(format!("rjagro-pg-concurrency-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok()?;

    let init = match std::process::Command::new("initdb")
        .args([
            "-D",
            dir.to_str()?,
            "-A",
            "trust",
            "-U",
            "postgres",
            "--no-locale",
            "-E",
            "UTF8",
            "--no-sync",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
    {
        Ok(out) => out,
        Err(e) => {
            eprintln!("initdb unavailable: {e}");
            let _ = std::fs::remove_dir_all(&dir);
            return None;
        }
    };
    if !init.status.success() {
        eprintln!("initdb failed: {}", String::from_utf8_lossy(&init.stderr));
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }

    let listener = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    drop(listener);

    let socket_dir = dir.to_str()?;
    let options = format!(
        "-p {port} -c listen_addresses=127.0.0.1 -c unix_socket_directories={socket_dir} -c fsync=off -c full_page_writes=off -c deadlock_timeout=100ms"
    );
    let started = match std::process::Command::new("pg_ctl")
        .args(["-D", dir.to_str()?, "-o", &options, "-w", "start"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .output()
    {
        Ok(out) => out,
        Err(e) => {
            eprintln!("pg_ctl start unavailable: {e}");
            let _ = std::fs::remove_dir_all(&dir);
            return None;
        }
    };
    if !started.status.success() {
        eprintln!(
            "pg_ctl start failed on port {port}: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    }
    let url = format!("postgres://postgres@127.0.0.1:{port}/postgres");
    Some((url, TempPostgres { dir }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_app_payments_sharing_accounts_with_fk_do_not_deadlock_or_lose_updates() {
    let (base_url, temp_pg) = match std::env::var("TEST_DATABASE_URL") {
        Ok(url) => (url, None),
        Err(_) => match start_temp_postgres() {
            Some((url, server)) => (url, Some(server)),
            None => {
                eprintln!(
                    "skipping PostgreSQL concurrency regression: set TEST_DATABASE_URL or install PostgreSQL"
                );
                return;
            }
        },
    };

    let mut admin_opt = ConnectOptions::new(base_url.clone());
    admin_opt.max_connections(1).sqlx_logging(false);
    let admin = Database::connect(admin_opt)
        .await
        .expect("connect PostgreSQL admin");
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let schema = format!("credit_flow_{pid}_{nanos}");
    admin
        .execute_unprepared(&format!("CREATE SCHEMA \"{schema}\""))
        .await
        .expect("create isolated schema");

    let mut opt = ConnectOptions::new(base_url.clone());
    opt.max_connections(6)
        .set_schema_search_path(schema.clone())
        .sqlx_logging(false);
    let db = Database::connect(opt)
        .await
        .expect("connect isolated schema");
    for stmt in PG_SCHEMA.split(';') {
        let stmt = stmt.trim();
        if !stmt.is_empty() {
            db.execute_unprepared(stmt)
                .await
                .expect("PostgreSQL schema");
        }
    }
    let seed = r#"
        INSERT INTO ledger_accounts (account_id, name, account_type, current_balance) VALUES
            (101, 'Cash', 'asset', 1000.00),
            (113, 'Customer Advances', 'liability', 0),
            (110, 'Receivable', 'asset', 500.00),
            (108, 'Sales', 'revenue', 2000.00);
        INSERT INTO traders (trader_id, name, phone_number, address, bank_account_no, bank_name, ifsc_code) VALUES
            (10, 'Legacy Trader', '9999999999', 'Addr', '123', 'Bank', 'IFSC');
        INSERT INTO app_traders (id, email, name, phone, credit_limit, credit_terms_days, password_hash, linked_trader_id) VALUES
            (1, 'trader1@test.local', 'App Trader', '8888888888', 50000.00, 7, 'hash', 10);
        INSERT INTO orders VALUES (1,'CONFIRMED',19);
        SELECT setval(pg_get_serial_sequence('traders', 'trader_id'), 100);
        SELECT setval(pg_get_serial_sequence('app_traders', 'id'), 100);
    "#;
    for stmt in seed.split(';') {
        let stmt = stmt.trim();
        if !stmt.is_empty() {
            db.execute_unprepared(stmt).await.expect("PostgreSQL seed");
        }
    }

    // Each pair shares accounts 101 and 110 and has FK inserts into ledger_entries,
    // so the previous SELECT FOR UPDATE upgrade deadlocked under KEY SHARE.
    for round in 0..20 {
        let amount = Decimal::from(1);
        let (first, second) = tokio::join!(
            create_trader_payment_handler(
                State(db.clone()),
                Path(1),
                Extension("42".to_string()),
                Extension(UserRole::Accountant),
                axum::Json(CreateTraderPaymentPayload {
                    amount,
                    payment_mode: "cash".to_string(),
                    screenshot_url: None,
                    idempotency_key: Some(uuid::Uuid::new_v4().to_string()),
                }),
            ),
            create_trader_payment_handler(
                State(db.clone()),
                Path(1),
                Extension("43".to_string()),
                Extension(UserRole::Supervisor),
                axum::Json(CreateTraderPaymentPayload {
                    amount,
                    payment_mode: "bank".to_string(),
                    screenshot_url: None,
                    idempotency_key: Some(uuid::Uuid::new_v4().to_string()),
                }),
            )
        );
        assert!(
            first.is_ok(),
            "first concurrent payment failed in round {round}: {first:?}"
        );
        assert!(
            second.is_ok(),
            "second concurrent payment failed in round {round}: {second:?}"
        );
    }

    assert_eq!(balance(&db, 101).await, dec("1040.00"));
    assert_eq!(balance(&db, 110).await, dec("481.00"));
    assert_eq!(balance(&db, 113).await, dec("21.00"));
    assert_eq!(
        trader_ledger_entries::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .len(),
        40
    );
    assert_eq!(
        trader_payments::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .len(),
        40
    );
    assert_eq!(
        ledger_entries::Entity::find().all(&db).await.unwrap().len(),
        80
    );
    assert_eq!(
        entity::payment_idempotency_keys::Entity::find()
            .all(&db)
            .await
            .unwrap()
            .len(),
        40
    );

    let _ = db.close().await;
    let _ = admin
        .execute_unprepared(&format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"))
        .await;
    let _ = admin.close().await;
    drop(temp_pg);
}

#[tokio::test]
async fn advance_split_top_up_and_supervisor_consumption() {
    let db = test_db().await;
    seed_base(&db).await;
    db.execute_unprepared(
        "INSERT INTO trader_ledger_entries (trader_id,type,amount) VALUES (1,'debit',10000)",
    )
    .await
    .unwrap();
    db.execute_unprepared("UPDATE ledger_accounts SET current_balance=10000 WHERE account_id=110")
        .await
        .unwrap();
    for (amount, expected) in [("12000", "2000"), ("500", "2500")] {
        let _ = create_trader_payment_handler(
            State(db.clone()),
            Path(1),
            Extension("5".into()),
            Extension(UserRole::Supervisor),
            axum::Json(CreateTraderPaymentPayload {
                amount: dec(amount),
                payment_mode: "bank".into(),
                screenshot_url: None,
                idempotency_key: Some(uuid::Uuid::new_v4().to_string()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(balance(&db, 110).await, Decimal::ZERO);
        if amount == "12000" {
            let journal = ledger_entries::Entity::find().all(&db).await.unwrap();
            assert_eq!(journal.len(), 3);
            assert!(journal
                .iter()
                .all(|leg| leg.txn_group_id == journal[0].txn_group_id));
            assert!(journal
                .iter()
                .any(|leg| leg.account_id == 101 && leg.debit == Some(dec("12000"))));
            assert!(journal
                .iter()
                .any(|leg| leg.account_id == 110 && leg.credit == Some(dec("10000"))));
            assert!(journal
                .iter()
                .any(|leg| leg.account_id == 113 && leg.credit == Some(dec("2000"))));
        }
        assert_eq!(balance(&db, 113).await, dec(expected));
        let trader = app_traders::Entity::find_by_id(1)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        let summary = super::trader_app::credit_summary(&db, &trader)
            .await
            .unwrap();
        assert_eq!(summary.remaining_credit, Some(dec("50000") + dec(expected)));
    }
    let _ = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".into()),
        Extension(UserRole::Supervisor),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(10),
            correction_reason: None,
            actual_weight: dec("100"),
            actual_birds: 10,
            entry_rate: dec("55"),
        }),
    )
    .await
    .unwrap();
    assert_eq!(balance(&db, 110).await, dec("3000"));
    assert_eq!(balance(&db, 113).await, Decimal::ZERO);
}

#[tokio::test]
async fn misconfigured_advance_account_rolls_back_and_allows_same_key_retry() {
    let db = test_db().await;
    seed_base(&db).await;
    db.execute_unprepared("UPDATE ledger_accounts SET account_type='asset' WHERE account_id=113")
        .await
        .unwrap();
    let key = uuid::Uuid::new_v4().to_string();
    let pay = || {
        create_trader_payment_handler(
            State(db.clone()),
            Path(1),
            Extension("5".into()),
            Extension(UserRole::Supervisor),
            axum::Json(CreateTraderPaymentPayload {
                amount: dec("100"),
                payment_mode: "cash".into(),
                screenshot_url: None,
                idempotency_key: Some(key.clone()),
            }),
        )
    };
    assert!(matches!(
        pay().await,
        Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR)
    ));
    assert_eq!(balance(&db, 101).await, dec("1000"));
    assert!(ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(trader_payments::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(trader_ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    db.execute_unprepared(
        "UPDATE ledger_accounts SET account_type='liability' WHERE account_id=113",
    )
    .await
    .unwrap();
    let id = pay().await.unwrap().0.id;
    assert_eq!(pay().await.unwrap().0.id, id);
    assert_eq!(balance(&db, 113).await, dec("100"));
    assert_eq!(balance(&db, 101).await, dec("1100"));
}

#[tokio::test]
async fn unreconciled_opening_advance_cannot_overdraw_the_liability() {
    let db = test_db().await;
    seed_base(&db).await;
    db.execute_unprepared(
        "INSERT INTO trader_ledger_entries (trader_id,type,amount) VALUES (1,'payment',500)",
    )
    .await
    .unwrap();
    let result = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".into()),
        Extension(UserRole::Supervisor),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(10),
            correction_reason: None,
            actual_weight: dec("100"),
            actual_birds: 10,
            entry_rate: dec("50"),
        }),
    )
    .await;
    assert!(result.is_err());
    assert_eq!(balance(&db, 113).await, Decimal::ZERO);
    assert_eq!(balance(&db, 110).await, dec("500"));
    assert!(batch_sales::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(ledger_entries::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
}
