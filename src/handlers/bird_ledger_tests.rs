use crate::handlers::batch_requirements::{
    approve_batch_requirement_handler, create_stock_return, delete_stock_return_handler,
};
use crate::handlers::batch_sales::create_batch_sale;
use crate::handlers::batches::create_batch;
use crate::handlers::bird_count_history::{create_bird_count_history, delete_bird_count_history};
use crate::handlers::bird_ledger::{
    apply_bird_movement, whole_positive_i32, BirdLedgerError, BirdMovementInput, BirdMovementKind,
};
use crate::handlers::inserts::{create_batch_closure_summary, create_bird_sell_history};
use crate::handlers::supervisor_app::close_order_handler;
use crate::models::{
    AllocateLine, ApprovePayload, CloseOrderPayload, CreateBatch, CreateBatchClosureSummary,
    CreateBatchSale, CreateBirdCountHistory, CreateBirdSellHistory, CreateStockReturn,
};
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::Extension;
use chrono::NaiveDate;
use entity::sea_orm_active_enums::PaymentType;
use entity::{
    batch_bird_movements, batch_closure_summary, batch_requirements, batch_sales, batches,
    bird_count_history, ledger_accounts, ledger_entries, orders, stock_returns,
};
use sea_orm::prelude::Decimal;
use sea_orm::{
    ColumnTrait, ConnectOptions, ConnectionTrait, Database, DatabaseConnection, EntityTrait,
    QueryFilter, TransactionTrait,
};
use std::str::FromStr;
use std::time::Duration;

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
CREATE TABLE users (
    user_id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    email TEXT NOT NULL,
    password TEXT NOT NULL,
    phone TEXT,
    role TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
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
CREATE TABLE items (
    item_code TEXT PRIMARY KEY,
    item_name TEXT NOT NULL,
    item_category TEXT NOT NULL,
    unit TEXT
);
CREATE TABLE inventory (
    item_code TEXT PRIMARY KEY,
    current_qty REAL NOT NULL,
    last_updated TEXT NOT NULL
);
CREATE TABLE inventory_movements (
    movement_id INTEGER PRIMARY KEY,
    item_code TEXT NOT NULL,
    qty_change REAL NOT NULL,
    movement_type TEXT NOT NULL,
    reference_id INTEGER,
    movement_date TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE purchases (
    purchase_id INTEGER PRIMARY KEY,
    item_code TEXT NOT NULL,
    cost_per_unit REAL NOT NULL,
    total_cost REAL,
    quantity REAL NOT NULL,
    purchase_date TEXT NOT NULL,
    supplier_id INTEGER NOT NULL,
    payment_type TEXT,
    created_by INTEGER,
    purchase_order_id INTEGER
);
CREATE TABLE stock_receipts (
    lot_id INTEGER PRIMARY KEY,
    purchase_id INTEGER,
    item_code TEXT NOT NULL,
    received_qty REAL NOT NULL,
    remaining_qty REAL NOT NULL,
    unit_cost REAL NOT NULL,
    received_date TEXT NOT NULL,
    supplier TEXT
);
CREATE TABLE batch_allocations (
    allocation_id INTEGER PRIMARY KEY,
    requirement_id INTEGER,
    allocated_qty REAL NOT NULL,
    allocation_date TEXT NOT NULL,
    allocated_value REAL NOT NULL,
    allocated_by INTEGER NOT NULL
);
CREATE TABLE batch_requirements (
    requirement_id INTEGER PRIMARY KEY,
    batch_id INTEGER NOT NULL,
    line_id INTEGER NOT NULL,
    supervisor_id INTEGER NOT NULL,
    item_code TEXT NOT NULL,
    quantity REAL NOT NULL,
    status TEXT NOT NULL,
    request_date TEXT NOT NULL
);
CREATE TABLE batch_allocation_lines (
    allocation_line_id INTEGER PRIMARY KEY,
    allocation_id INTEGER NOT NULL,
    batch_id INTEGER,
    lot_id INTEGER NOT NULL,
    qty REAL NOT NULL,
    unit_cost REAL NOT NULL,
    line_value REAL NOT NULL
);
CREATE TABLE stock_returns (
    return_id INTEGER PRIMARY KEY,
    allocation_line_id INTEGER NOT NULL,
    batch_id INTEGER NOT NULL,
    return_qty REAL NOT NULL,
    unit_cost REAL NOT NULL,
    return_value REAL NOT NULL,
    return_date TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE bird_count_history (
    record_id INTEGER PRIMARY KEY,
    batch_id INTEGER NOT NULL,
    record_date TEXT NOT NULL,
    deaths INTEGER NOT NULL DEFAULT 0,
    additions INTEGER NOT NULL DEFAULT 0,
    notes TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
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
CREATE TABLE batch_sales (
    id INTEGER PRIMARY KEY,
    order_id INTEGER,
    sale_origin TEXT,
    item_code TEXT NOT NULL,
    batch_id INTEGER NOT NULL,
    trader_id INTEGER NOT NULL,
    app_trader_id INTEGER,
    avg_weight REAL NOT NULL,
    rate REAL NOT NULL,
    quantity REAL NOT NULL,
    value REAL NOT NULL,
    payment_type TEXT NOT NULL,
    sale_date TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE batch_sale_voids (
    void_id INTEGER PRIMARY KEY, sale_id INTEGER, reason TEXT, voided_by INTEGER,
    voided_at TEXT, txn_group_id TEXT
);
CREATE TABLE bird_sell_history (
    sale_id INTEGER PRIMARY KEY,
    batch_id INTEGER NOT NULL,
    trader_id INTEGER NOT NULL,
    sale_date TEXT NOT NULL,
    quantity_sold INTEGER NOT NULL,
    price_per_bird REAL NOT NULL,
    total_amount REAL NOT NULL,
    notes TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE batch_closure_summary (
    id INTEGER PRIMARY KEY,
    batch_id INTEGER NOT NULL,
    start_date TEXT NOT NULL,
    end_date TEXT NOT NULL,
    initial_chicken_count INTEGER NOT NULL,
    available_chicken_count INTEGER NOT NULL,
    revenue REAL NOT NULL DEFAULT 0,
    gross_profit REAL NOT NULL DEFAULT 0
);
CREATE TABLE timeslots (
    timeslot_id INTEGER PRIMARY KEY,
    batch_id INTEGER NOT NULL,
    slot_start TEXT NOT NULL,
    slot_end TEXT NOT NULL,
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
    batch_sale_id INTEGER,
    trader_id INTEGER NOT NULL,
    order_id INTEGER,
    type TEXT NOT NULL,
    amount REAL NOT NULL,
    payment_mode TEXT,
    screenshot_url TEXT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
"#;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn date(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap()
}

async fn connect(db: &DatabaseConnection) {
    for stmt in SCHEMA.split(';') {
        let stmt = stmt.trim();
        if !stmt.is_empty() {
            db.execute_unprepared(stmt).await.expect("create schema");
        }
    }
}

async fn test_db() -> DatabaseConnection {
    let mut opt = ConnectOptions::new("sqlite::memory:");
    opt.max_connections(1).sqlx_logging(false);
    let db = Database::connect(opt).await.expect("sqlite test db");
    connect(&db).await;
    seed_base(&db).await;
    db
}

async fn file_db(path: &std::path::Path) -> DatabaseConnection {
    let url = format!("sqlite://{}?mode=rwc", path.display());
    let mut opt = ConnectOptions::new(url);
    opt.max_connections(1)
        .sqlx_logging(false)
        .map_sqlx_sqlite_opts(|o| o.busy_timeout(Duration::from_secs(10)));
    Database::connect(opt).await.expect("sqlite file db")
}

async fn seed_base(db: &DatabaseConnection) {
    let sql = r#"
        INSERT INTO ledger_accounts (account_id, name, account_type, current_balance, created_at) VALUES
            (101, 'cash', 'asset', 10000.00, '2027-01-01T00:00:00+00:00'),
            (102, 'medicine', 'asset', 0, '2027-01-01T00:00:00+00:00'),
            (103, 'feed', 'asset', 0, '2027-01-01T00:00:00+00:00'),
            (104, 'chicks', 'asset', 1000.00, '2027-01-01T00:00:00+00:00'),
            (105, 'birds', 'asset', 0, '2027-01-01T00:00:00+00:00'),
            (107, 'farm-expense', 'expense', 0, '2027-01-01T00:00:00+00:00'),
            (108, 'sales', 'revenue', 0, '2027-01-01T00:00:00+00:00'),
            (110, 'receivable', 'asset', 0, '2027-01-01T00:00:00+00:00');
        INSERT INTO users (user_id, name, email, password, phone, role, created_at) VALUES
            (5, 'Supervisor', 'sup@test.local', 'hash', NULL, 'supervisor', '2027-01-01T00:00:00+00:00'),
            (42, 'Admin', 'admin@test.local', 'hash', NULL, 'admin', '2027-01-01T00:00:00+00:00');
        INSERT INTO traders (trader_id, name, phone_number, address, bank_account_no, bank_name, ifsc_code, created_at) VALUES
            (10, 'Legacy Trader', '9999999999', 'Addr', '123', 'Bank', 'IFSC', '2027-01-01T00:00:00+00:00');
        INSERT INTO app_traders (id, email, name, phone, credit_limit, credit_terms_days, created_at, password_hash, linked_trader_id) VALUES
            (1, 'trader1@test.local', 'App Trader', '8888888888', 50000.00, 7, '2027-01-01T00:00:00+00:00', 'hash', 10);
        INSERT INTO items (item_code, item_name, item_category, unit) VALUES
            ('CHICK1', 'Chicks', 'chicks', 'birds'),
            ('FEED1', 'Feed', 'feed', 'kg');
        INSERT INTO inventory (item_code, current_qty, last_updated) VALUES
            ('CHICK1', 100, '2027-01-01T00:00:00+00:00'),
            ('FEED1', 100, '2027-01-01T00:00:00+00:00');
        INSERT INTO purchases (purchase_id, item_code, cost_per_unit, total_cost, quantity, purchase_date, supplier_id, payment_type, created_by, purchase_order_id) VALUES
            (1, 'CHICK1', 10.00, 1000.00, 100, '2027-01-01', 1, 'CASH', 42, NULL);
        INSERT INTO stock_receipts (lot_id, purchase_id, item_code, received_qty, remaining_qty, unit_cost, received_date, supplier) VALUES
            (1, 1, 'CHICK1', 100, 100, 10.00, '2027-01-01', NULL);
        INSERT INTO batches (batch_id, line_id, supervisor_id, farmer_id, start_date, end_date, initial_bird_count, current_bird_count, status, created_at, avg_body_weight, activated_at, closed_at, farm_id, bird_ledger_opening_count, bird_ledger_reconciled_at, bird_ledger_reconciled_by) VALUES
            (20, 1, 5, 1, '2027-01-01', '2027-01-07', 100, 100, 'live', '2027-01-01T00:00:00+00:00', 2.0, NULL, NULL, NULL, 100, '2027-01-01T00:00:00+00:00', 42);
        INSERT INTO timeslots (timeslot_id, batch_id, slot_start, slot_end, created_at) VALUES
            (30, 20, '09:00:00', '10:00:00', '2027-01-01T00:00:00+00:00');
    "#;
    for stmt in sql.split(';') {
        let stmt = stmt.trim();
        if !stmt.is_empty() {
            db.execute_unprepared(stmt).await.expect("seed base");
        }
    }
}

async fn batch_row(db: &DatabaseConnection, batch_id: i32) -> batches::Model {
    batches::Entity::find_by_id(batch_id)
        .one(db)
        .await
        .unwrap()
        .unwrap()
}

async fn movements(db: &DatabaseConnection, batch_id: i32) -> Vec<batch_bird_movements::Model> {
    batch_bird_movements::Entity::find()
        .filter(batch_bird_movements::Column::BatchId.eq(batch_id))
        .all(db)
        .await
        .unwrap()
}

fn sale_payload(batch_id: i32, quantity: Decimal) -> CreateBatchSale {
    CreateBatchSale {
        item_code: "CHICK1".to_string(),
        batch_id,
        trader_id: 10,
        avg_weight: dec("10"),
        rate: dec("100"),
        quantity,
        payment_type: PaymentType::Cash,
        created_by: 42,
        app_trader_id: None,
        sale_date: date(2027, 1, 2),
    }
}

#[test]
fn whole_quantity_rejects_zero_negative_fractional_and_overflow() {
    for raw in [
        "0",
        "-1",
        "1.5",
        "0.25",
        "2147483648",
        "999999999999999999999",
    ] {
        assert!(
            whole_positive_i32(dec(raw), "qty").is_err(),
            "expected {} to be rejected",
            raw
        );
    }
    assert_eq!(whole_positive_i32(dec("25"), "qty").unwrap(), 25);
    assert_eq!(whole_positive_i32(dec("10.00"), "qty").unwrap(), 10);
    assert_eq!(whole_positive_i32(dec("25.000"), "qty").unwrap(), 25);
    assert_eq!(
        whole_positive_i32(dec("2147483647"), "qty").unwrap(),
        i32::MAX
    );
}

#[tokio::test]
async fn advance_guard_blocks_legacy_receivables_even_without_a_limit() {
    let db = test_db().await;
    db.execute_unprepared("UPDATE app_traders SET credit_limit = NULL WHERE id = 1")
        .await
        .unwrap();
    let mut sale = sale_payload(20, dec("1"));
    sale.payment_type = PaymentType::Receivable;
    let result = create_batch_sale(State(db.clone()), Extension("42".into()), axum::Json(sale)).await;
    assert_eq!(result.unwrap_err(), axum::http::StatusCode::CONFLICT);
    assert!(batch_sales::Entity::find().all(&db).await.unwrap().is_empty());
}

#[tokio::test]
async fn advance_guard_rejects_unallocated_journals_and_purchases() {
    use crate::models::{CreateLedgerEntry, CreatePurchase};
    let db = test_db().await;
    db.execute_unprepared(
        "INSERT INTO ledger_accounts (account_id, name, account_type, current_balance)
         VALUES (113, 'Customer Advances', 'liability', 100)",
    )
    .await
    .unwrap();
    let entry = CreateLedgerEntry {
        account_id: 113,
        debit: None,
        credit: Some(dec("10")),
        txn_date: date(2027, 1, 2),
        narration: None,
        reference_table: None,
        reference_id: None,
        created_by: Some(42),
    };
    let result = super::inserts::create_ledger_entry(State(db.clone()), axum::Json(entry)).await;
    assert_eq!(result.unwrap_err(), axum::http::StatusCode::BAD_REQUEST);
    for (inventory_account_id, payment_account_id) in [(113, 101), (104, 113)] {
        let purchase = CreatePurchase {
            item_code: "CHICK1".into(),
            quantity: dec("1"),
            cost_per_unit: dec("10"),
            purchase_date: date(2027, 1, 2),
            supplier_id: 1,
            supplier: None,
            created_by: Some(42),
            inventory_account_id,
            payment_account_id,
            payment_type: PaymentType::Cash,
        };
        let result = super::purchases::create_purchase(State(db.clone()), axum::Json(purchase)).await;
        assert_eq!(result.unwrap_err(), axum::http::StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn direct_sale_rejects_oversell_without_summary_and_rolls_back() {
    let db = test_db().await;
    db.execute_unprepared(
        "UPDATE batches SET current_bird_count = 5, initial_bird_count = 5 WHERE batch_id = 20",
    )
    .await
    .unwrap();

    let err = create_batch_sale(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(sale_payload(20, dec("6"))),
    )
    .await
    .unwrap_err();
    assert_eq!(err, axum::http::StatusCode::CONFLICT);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 5);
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
    assert!(movements(&db, 20).await.is_empty());
    // No closure summary exists; oversell was still prevented.
    assert!(batch_closure_summary::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());

    for bad in ["0", "-2", "1.5"] {
        let status = create_batch_sale(
            State(db.clone()),
            Extension("42".to_string()),
            axum::Json(sale_payload(20, dec(bad))),
        )
        .await
        .unwrap_err();
        assert_eq!(status, axum::http::StatusCode::BAD_REQUEST);
    }
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 5);

    let ok = create_batch_sale(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(sale_payload(20, dec("5"))),
    )
    .await
    .expect("sale within stock");
    assert_eq!(ok.0.quantity, dec("5"));
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 0);
    let mv = movements(&db, 20).await;
    assert_eq!(mv.len(), 1);
    assert_eq!(mv[0].movement_type, "sale");
    assert_eq!(mv[0].qty_change, -5);
    assert_eq!(mv[0].source_table, "batch_sales");
    assert_eq!(mv[0].source_id, ok.0.id);
    assert_eq!(mv[0].actor_id, Some(42));
}

#[tokio::test]
async fn direct_sale_and_supervisor_close_share_the_live_stock_guard() {
    let db = test_db().await;
    db.execute_unprepared(
        "UPDATE batches SET current_bird_count = 5, initial_bird_count = 5 WHERE batch_id = 20;
         INSERT INTO orders (order_id, inquiry_number, trader_id, batch_id, timeslot_id, requested_weight, status, actual_weight, actual_birds, entry_rate, total_amount, rejection_reason, created_at, weight_entered_at, confirmed_at, cancelled_at, rejected_at, expired_at) VALUES
            (1, 'INQ-1', 1, 20, 30, 100.00, 'WEIGHT_ENTERED', 100.00, 3, 100.00, NULL, NULL, '2027-01-01T00:00:00+00:00', '2027-01-01T01:00:00+00:00', NULL, NULL, NULL, NULL);",
    )
    .await
    .unwrap();

    // Direct web sale takes 3 of 5, no summary exists.
    let _ = create_batch_sale(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(sale_payload(20, dec("3"))),
    )
    .await
    .expect("web sale");
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 2);

    // Supervisor close of a 3-bird order must fail and roll back the order.
    let err = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".to_string()),
        Extension(entity::sea_orm_active_enums::UserRole::Supervisor),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(3),
            correction_reason: Some("Reweighed".into()),
            actual_weight: dec("100.00"),
            actual_birds: 3,
            entry_rate: dec("100.00"),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, axum::http::StatusCode::CONFLICT);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 2);
    let order = orders::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        order.status,
        entity::sea_orm_active_enums::OrderStatus::WeightEntered
    );
    assert_eq!(batch_sales::Entity::find().all(&db).await.unwrap().len(), 1);

    // Closing for the 2 remaining birds succeeds and uses the same ledger.
    let closed = close_order_handler(
        State(db.clone()),
        Path(1),
        Extension("5".to_string()),
        Extension(entity::sea_orm_active_enums::UserRole::Supervisor),
        axum::Json(CloseOrderPayload {
            expected_weight: Some(dec("100")),
            expected_birds: Some(3),
            correction_reason: Some("Reweighed".into()),
            actual_weight: dec("50.00"),
            actual_birds: 2,
            entry_rate: dec("100.00"),
        }),
    )
    .await
    .expect("close within remaining stock");
    assert_eq!(closed.0.status, "CONFIRMED");
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 0);
    let mv = movements(&db, 20).await;
    assert_eq!(mv.len(), 2);
    assert!(mv.iter().all(|m| m.movement_type == "sale"));
    assert_eq!(mv.iter().map(|m| m.qty_change).sum::<i32>(), -5);
}

#[tokio::test]
async fn sale_rolls_back_financials_and_movement_if_a_later_write_fails() {
    let db = test_db().await;
    // Force update_batch_financials (after ledger entries + bird movement) to fail.
    db.execute_unprepared("DROP TABLE batch_closure_summary")
        .await
        .unwrap();
    let err = create_batch_sale(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(sale_payload(20, dec("10"))),
    )
    .await
    .unwrap_err();
    assert_eq!(err, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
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
    assert!(movements(&db, 20).await.is_empty());
    let cash = ledger_accounts::Entity::find_by_id(101)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cash.current_balance, dec("10000.00"));
}

#[tokio::test]
async fn sale_reversal_restores_birds_once_and_legacy_sale_is_not_adjusted() {
    let db = test_db().await;
    let sale = create_batch_sale(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(sale_payload(20, dec("30"))),
    )
    .await
    .expect("sale")
    .0;
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 70);

    // Exercise the stock component here. The PostgreSQL void tests exercise
    // the full admin operation, including accounting and summary revenue.
    let txn = db.begin().await.unwrap();
    assert!(super::bird_ledger::reverse_if_ledgered(
        &txn,
        20,
        "batch_sales",
        sale.id,
        Some(42),
        date(2027, 1, 8),
        "Void".into()
    )
    .await
    .unwrap());
    txn.commit().await.unwrap();
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    let mv = movements(&db, 20).await;
    assert_eq!(mv.len(), 2);
    let reversal = mv
        .iter()
        .find(|m| m.movement_type == "sale_reversal")
        .unwrap();
    assert_eq!(reversal.qty_change, 30);
    assert_eq!(
        reversal.reverses_movement_id,
        Some(
            mv.iter()
                .find(|m| m.movement_type == "sale")
                .unwrap()
                .movement_id
        )
    );
    assert_eq!(reversal.actor_id, Some(42));

    let txn = db.begin().await.unwrap();
    let again = super::bird_ledger::reverse_if_ledgered(
        &txn,
        20,
        "batch_sales",
        sale.id,
        Some(42),
        date(2027, 1, 8),
        "Repeat".into(),
    )
    .await;
    assert!(matches!(
        again,
        Err(BirdLedgerError::AlreadyReversed { .. })
    ));
    txn.rollback().await.unwrap();
    assert_eq!(movements(&db, 20).await.len(), 2);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);

    // A legacy sale with no ledger movement must not restore birds on delete:
    // its effect is already part of the verified opening reconciliation.
    db.execute_unprepared(
        "INSERT INTO batch_sales (id, item_code, batch_id, trader_id, avg_weight, rate, quantity, value, payment_type, sale_date) VALUES
            (900, 'CHICK1', 20, 10, 10, 100, 12, 1200, 'CASH', '2026-12-31');",
    )
    .await
    .unwrap();
    let txn = db.begin().await.unwrap();
    assert!(!super::bird_ledger::reverse_if_ledgered(
        &txn,
        20,
        "batch_sales",
        900,
        Some(42),
        date(2027, 1, 8),
        "Legacy".into()
    )
    .await
    .unwrap());
    txn.commit().await.unwrap();
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    assert_eq!(movements(&db, 20).await.len(), 2);
}

#[tokio::test]
async fn summary_available_count_follows_live_stock_and_ignores_stale_payload() {
    let db = test_db().await;
    db.execute_unprepared(
        "INSERT INTO batch_closure_summary (id, batch_id, start_date, end_date, initial_chicken_count, available_chicken_count, revenue, gross_profit) VALUES
            (1, 20, '2027-01-01', '2027-01-07', 999, 999, 0, 0);
         UPDATE batches SET current_bird_count = 100, initial_bird_count = 100 WHERE batch_id = 20;",
    )
    .await
    .unwrap();

    // Re-closing with stale 999 payload must keep the live stock (100).
    let summary = create_batch_closure_summary(
        State(db.clone()),
        axum::Json(CreateBatchClosureSummary {
            batch_id: 20,
            start_date: date(2027, 1, 1),
            end_date: date(2027, 1, 8),
            initial_chicken_count: 999,
            available_chicken_count: 999,
            revenue: dec("0"),
        }),
    )
    .await
    .expect("summary close")
    .0;
    assert_eq!(summary.initial_chicken_count, 100);
    assert_eq!(summary.available_chicken_count, 100);

    let sale = create_batch_sale(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(sale_payload(20, dec("10"))),
    )
    .await
    .expect("sale")
    .0;
    let summary = batch_closure_summary::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(summary.available_chicken_count, 90);
    assert_eq!(summary.revenue, dec("1000"));

    let txn = db.begin().await.unwrap();
    assert!(super::bird_ledger::reverse_if_ledgered(
        &txn,
        20,
        "batch_sales",
        sale.id,
        Some(42),
        date(2027, 1, 8),
        "Void".into()
    )
    .await
    .unwrap());
    txn.commit().await.unwrap();
    let summary = batch_closure_summary::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(summary.available_chicken_count, 100);
    // Stock synchronization alone must never alter revenue.
    assert_eq!(summary.revenue, dec("1000"));
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
}

#[tokio::test]
async fn legacy_allocation_cannot_bypass_chick_approval() {
    let db = test_db().await;
    db.execute_unprepared("INSERT INTO batch_requirements (requirement_id, batch_id, line_id, supervisor_id, item_code, quantity, status, request_date) VALUES (33,20,1,5,'CHICK1',5,'pending','2027-01-02')")
        .await.unwrap();
    let result = super::inserts::create_batch_allocation(
        State(db.clone()),
        Extension("42".into()),
        axum::Json(crate::models::CreateBatchAllocation {
            requirement_id: 33,
            allocated_qty: dec("5"),
            allocation_date: date(2027, 1, 2),
            allocated_by: 42,
        }),
    )
    .await;
    assert_eq!(result.unwrap_err(), axum::http::StatusCode::CONFLICT);
    assert!(entity::batch_allocations::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());
    assert!(movements(&db, 20).await.is_empty());
}

#[tokio::test]
async fn create_batch_initial_placement_and_later_chick_allocation_count_once() {
    let db = test_db().await;
    let created = create_batch(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateBatch {
            line_id: 1,
            supervisor_id: 5,
            farmer_id: 1,
            start_date: date(2027, 1, 1),
            end_date: date(2027, 1, 10),
            initial_bird_count: 10,
            chick_item_code: vec!["CHICK1".to_string()],
            created_by: 42,
        }),
    )
    .await
    .expect("create batch")
    .0;
    assert_eq!(created.current_bird_count, 10);
    assert_eq!(created.initial_bird_count, 10);
    assert!(created.bird_ledger_reconciled_at.is_some());
    let mv = movements(&db, created.batch_id).await;
    assert_eq!(mv.len(), 1);
    assert_eq!(mv[0].movement_type, "initial");
    assert_eq!(mv[0].qty_change, 10);
    assert_eq!(mv[0].source_table, "batches");
    assert_eq!(mv[0].balance_after, 10);

    // Pending chick requirement approved later adds birds exactly once; the
    // auto history row is a log only and removing it does not alter stock.
    db.execute_unprepared(&format!(
        "INSERT INTO batch_requirements (requirement_id, batch_id, line_id, supervisor_id, item_code, quantity, status, request_date) VALUES
            (7, {}, 1, 5, 'CHICK1', 5, 'pending', '2027-01-02');
         UPDATE stock_receipts SET remaining_qty = 85 WHERE lot_id = 1;",
        created.batch_id
    ))
    .await
    .unwrap();

    let response = approve_batch_requirement_handler(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(ApprovePayload {
            requirement_id: 7,
            lines: vec![AllocateLine {
                lot_id: 1,
                qty: dec("5"),
            }],
            allocation_date: date(2027, 1, 2),
            allocated_by: 42,
        }),
    )
    .await
    .into_response();
    assert_eq!(response.status(), axum::http::StatusCode::OK);

    let batch = batch_row(&db, created.batch_id).await;
    assert_eq!(batch.current_bird_count, 15);
    assert_eq!(batch.initial_bird_count, 15);
    let mv = movements(&db, created.batch_id).await;
    assert_eq!(mv.len(), 2);
    assert_eq!(
        mv.iter()
            .filter(|m| m.movement_type == "chick_allocation")
            .count(),
        1
    );
    let alloc_mv = mv
        .iter()
        .find(|m| m.movement_type == "chick_allocation")
        .unwrap();
    assert_eq!(alloc_mv.qty_change, 5);
    assert_eq!(alloc_mv.source_table, "batch_allocations");
    assert_eq!(alloc_mv.balance_after, 15);

    let history = bird_count_history::Entity::find()
        .filter(bird_count_history::Column::BatchId.eq(created.batch_id))
        .all(&db)
        .await
        .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].additions, 5);
    delete_bird_count_history(
        State(db.clone()),
        Path(history[0].record_id),
        Extension("42".to_string()),
    )
    .await
    .expect("delete auto history");
    assert_eq!(
        batch_row(&db, created.batch_id).await.current_bird_count,
        15
    );
    assert_eq!(movements(&db, created.batch_id).await.len(), 2);
}

#[tokio::test]
async fn chick_allocation_rejects_fractional_and_unreconciled_batch() {
    let db = test_db().await;
    db.execute_unprepared(
        "INSERT INTO batch_requirements (requirement_id, batch_id, line_id, supervisor_id, item_code, quantity, status, request_date) VALUES
            (8, 20, 1, 5, 'CHICK1', 5, 'pending', '2027-01-02');",
    )
    .await
    .unwrap();
    let status = approve_batch_requirement_handler(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(ApprovePayload {
            requirement_id: 8,
            lines: vec![AllocateLine {
                lot_id: 1,
                qty: dec("5.5"),
            }],
            allocation_date: date(2027, 1, 2),
            allocated_by: 42,
        }),
    )
    .await
    .into_response()
    .status();
    assert_eq!(status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    let req = batch_requirements::Entity::find_by_id(8)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        req.status,
        entity::sea_orm_active_enums::RequirementStatus::Pending
    );

    // Unreconciled legacy batch blocks all bird mutations.
    db.execute_unprepared(
        "UPDATE batches SET bird_ledger_reconciled_at = NULL, bird_ledger_opening_count = NULL WHERE batch_id = 20;",
    )
    .await
    .unwrap();
    let err = create_batch_sale(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(sale_payload(20, dec("1"))),
    )
    .await
    .unwrap_err();
    assert_eq!(err, axum::http::StatusCode::CONFLICT);
    let history = create_bird_count_history(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateBirdCountHistory {
            batch_id: 20,
            record_date: date(2027, 1, 2),
            deaths: 1,
            additions: 0,
            notes: None,
        }),
    )
    .await;
    assert_eq!(history.unwrap_err(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    assert!(movements(&db, 20).await.is_empty());
}

#[tokio::test]
async fn manual_additions_mortality_and_reversals_do_not_double_adjust() {
    let db = test_db().await;
    let addition = create_bird_count_history(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateBirdCountHistory {
            batch_id: 20,
            record_date: date(2027, 1, 2),
            deaths: 0,
            additions: 10,
            notes: Some("found chicks".to_string()),
        }),
    )
    .await
    .expect("addition")
    .0;
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 110);

    let mortality = create_bird_count_history(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateBirdCountHistory {
            batch_id: 20,
            record_date: date(2027, 1, 3),
            deaths: 4,
            additions: 0,
            notes: None,
        }),
    )
    .await
    .expect("mortality")
    .0;
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 106);

    // Negative/both-zero history rejected with no movement.
    for (add, dead) in [(0, 0), (-1, 2), (2, -1)] {
        let res = create_bird_count_history(
            State(db.clone()),
            Extension("42".to_string()),
            axum::Json(CreateBirdCountHistory {
                batch_id: 20,
                record_date: date(2027, 1, 4),
                deaths: dead,
                additions: add,
                notes: None,
            }),
        )
        .await;
        assert_eq!(res.unwrap_err(), axum::http::StatusCode::BAD_REQUEST);
    }
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 106);

    delete_bird_count_history(
        State(db.clone()),
        Path(mortality.record_id),
        Extension("42".to_string()),
    )
    .await
    .expect("reverse mortality");
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 110);
    let mv = movements(&db, 20).await;
    assert_eq!(mv.len(), 3);
    assert_eq!(
        mv.iter()
            .filter(|m| m.movement_type == "mortality_reversal")
            .count(),
        1
    );
    assert_eq!(
        mv.iter()
            .find(|m| m.movement_type == "mortality_reversal")
            .unwrap()
            .qty_change,
        4
    );

    // Second delete cannot double-reverse.
    let again = delete_bird_count_history(
        State(db.clone()),
        Path(mortality.record_id),
        Extension("42".to_string()),
    )
    .await;
    assert!(again.is_err());
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 110);
    assert_eq!(movements(&db, 20).await.len(), 3);

    delete_bird_count_history(
        State(db.clone()),
        Path(addition.record_id),
        Extension("42".to_string()),
    )
    .await
    .expect("reverse addition");
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    assert_eq!(movements(&db, 20).await.len(), 4);
    // No history row remains after deletion.
    assert!(bird_count_history::Entity::find()
        .filter(bird_count_history::Column::BatchId.eq(20))
        .all(&db)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn chick_stock_return_and_deletion_adjust_birds_once_without_death_rows() {
    let db = test_db().await;
    db.execute_unprepared(
        "INSERT INTO batch_requirements (requirement_id, batch_id, line_id, supervisor_id, item_code, quantity, status, request_date) VALUES
            (1, 20, 1, 5, 'CHICK1', 50, 'accept', '2027-01-01');
         INSERT INTO batch_allocations (allocation_id, requirement_id, allocated_qty, allocation_date, allocated_value, allocated_by) VALUES
            (1, 1, 50, '2027-01-01', 500, 42);
         INSERT INTO batch_allocation_lines (allocation_line_id, allocation_id, batch_id, lot_id, qty, unit_cost, line_value) VALUES
            (1, 1, 20, 1, 50, 10, 500);
         UPDATE stock_receipts SET remaining_qty = 50 WHERE lot_id = 1;",
    )
    .await
    .unwrap();

    // Fractional chick return is rejected with no inventory/bird/ledger writes.
    let bad = create_stock_return(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateStockReturn {
            allocation_line_id: 1,
            batch_id: 20,
            return_qty: dec("20.5"),
            unit_cost: dec("10"),
            return_value: dec("0"),
            return_date: date(2027, 1, 3),
        }),
    )
    .await
    .into_response();
    assert_eq!(bad.status(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    assert!(stock_returns::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());

    let response = create_stock_return(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateStockReturn {
            allocation_line_id: 1,
            batch_id: 20,
            return_qty: dec("20"),
            unit_cost: dec("10"),
            return_value: dec("0"),
            return_date: date(2027, 1, 3),
        }),
    )
    .await
    .into_response();
    assert_eq!(response.status(), axum::http::StatusCode::CREATED);
    let batch = batch_row(&db, 20).await;
    assert_eq!(batch.current_bird_count, 80);
    assert_eq!(batch.initial_bird_count, 80);
    let ret = stock_returns::Entity::find().all(&db).await.unwrap();
    assert_eq!(ret.len(), 1);
    assert_eq!(ret[0].return_value, dec("200.00"));
    let mv = movements(&db, 20).await;
    assert_eq!(mv.len(), 1);
    assert_eq!(mv[0].movement_type, "stock_return");
    assert_eq!(mv[0].qty_change, -20);
    assert_eq!(mv[0].source_table, "stock_returns");
    assert_eq!(mv[0].source_id, ret[0].return_id);
    // Returned birds are not recorded as deaths.
    assert!(bird_count_history::Entity::find()
        .filter(bird_count_history::Column::BatchId.eq(20))
        .all(&db)
        .await
        .unwrap()
        .is_empty());

    let del = delete_stock_return_handler(
        State(db.clone()),
        Path(ret[0].return_id),
        Extension("42".to_string()),
    )
    .await
    .into_response();
    assert_eq!(del.status(), axum::http::StatusCode::OK);
    let batch = batch_row(&db, 20).await;
    assert_eq!(batch.current_bird_count, 100);
    assert_eq!(batch.initial_bird_count, 100);
    let mv = movements(&db, 20).await;
    assert_eq!(mv.len(), 2);
    let rev = mv
        .iter()
        .find(|m| m.movement_type == "stock_return_reversal")
        .unwrap();
    assert_eq!(rev.qty_change, 20);
    assert_eq!(rev.actor_id, Some(42));
    assert!(stock_returns::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());

    // Legacy return row with no ledger movement is deleted without adjusting birds.
    db.execute_unprepared(
        "INSERT INTO stock_returns (return_id, allocation_line_id, batch_id, return_qty, unit_cost, return_value, return_date) VALUES
            (77, 1, 20, 5, 10, 50, '2026-12-31');
         UPDATE inventory SET current_qty = 55 WHERE item_code = 'CHICK1';
         UPDATE stock_receipts SET remaining_qty = 55 WHERE lot_id = 1;",
    )
    .await
    .unwrap();
    let legacy =
        delete_stock_return_handler(State(db.clone()), Path(77), Extension("42".to_string()))
            .await
            .into_response();
    assert_eq!(legacy.status(), axum::http::StatusCode::OK);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    assert_eq!(movements(&db, 20).await.len(), 2);
}

#[tokio::test]
async fn atomic_guard_rejects_negative_balance_and_movement_uniqueness_holds() {
    let db = test_db().await;
    let txn = db.begin().await.unwrap();
    let first = apply_bird_movement(
        &txn,
        BirdMovementInput {
            batch_id: 20,
            kind: BirdMovementKind::Sale,
            delta: -60,
            movement_date: date(2027, 1, 2),
            actor_id: Some(42),
            source_table: "batch_sales",
            source_id: 501,
            reverses_movement_id: None,
            notes: "first".to_string(),
        },
    )
    .await
    .expect("first deduction");
    assert_eq!(first.balance_after, 40);

    let second = apply_bird_movement(
        &txn,
        BirdMovementInput {
            batch_id: 20,
            kind: BirdMovementKind::Sale,
            delta: -41,
            movement_date: date(2027, 1, 2),
            actor_id: Some(42),
            source_table: "batch_sales",
            source_id: 502,
            reverses_movement_id: None,
            notes: "oversell".to_string(),
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(
        second,
        BirdLedgerError::InsufficientStock {
            requested: 41,
            available: 40,
            ..
        }
    ));

    let duplicate = apply_bird_movement(
        &txn,
        BirdMovementInput {
            batch_id: 20,
            kind: BirdMovementKind::Sale,
            delta: -1,
            movement_date: date(2027, 1, 2),
            actor_id: Some(42),
            source_table: "batch_sales",
            source_id: 501,
            reverses_movement_id: None,
            notes: "duplicate".to_string(),
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(duplicate, BirdLedgerError::DuplicateSource { .. }));
    txn.rollback().await.unwrap();

    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    assert!(movements(&db, 20).await.is_empty());
}

#[tokio::test]
async fn concurrent_sales_cannot_oversell_the_same_batch() {
    let path = std::env::temp_dir().join(format!(
        "rjagro_bird_ledger_concurrency_{}.sqlite",
        uuid::Uuid::new_v4()
    ));
    {
        let setup = file_db(&path).await;
        connect(&setup).await;
        seed_base(&setup).await;
        setup
            .execute_unprepared("UPDATE batches SET current_bird_count = 10, initial_bird_count = 10 WHERE batch_id = 20")
            .await
            .unwrap();
        drop(setup);
    }
    let db1 = file_db(&path).await;
    let db2 = file_db(&path).await;

    let p1 = sale_payload(20, dec("8"));
    let p2 = sale_payload(20, dec("8"));
    let (r1, r2) = tokio::join!(
        create_batch_sale(
            State(db1.clone()),
            Extension("42".to_string()),
            axum::Json(p1)
        ),
        create_batch_sale(
            State(db2.clone()),
            Extension("42".to_string()),
            axum::Json(p2)
        ),
    );

    let successes = [r1.is_ok(), r2.is_ok()].iter().filter(|ok| **ok).count();
    assert_eq!(
        successes, 1,
        "exactly one of two competing 8-bird sales may win"
    );
    assert_eq!(batch_row(&db1, 20).await.current_bird_count, 2);
    let sales = batch_sales::Entity::find().all(&db1).await.unwrap();
    assert_eq!(sales.len(), 1);
    let mv = movements(&db1, 20).await;
    assert_eq!(mv.len(), 1);
    assert_eq!(mv[0].qty_change, -8);
    assert_eq!(mv[0].balance_after, 2);
    // Losing transaction left no ledger entries behind.
    assert_eq!(
        ledger_entries::Entity::find()
            .all(&db1)
            .await
            .unwrap()
            .len(),
        2
    );

    drop(db1);
    drop(db2);
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn legacy_bird_sell_history_is_not_a_second_physical_deduction() {
    let db = test_db().await;
    let _ = create_bird_sell_history(
        State(db.clone()),
        axum::Json(CreateBirdSellHistory {
            batch_id: 20,
            trader_id: 10,
            sale_date: date(2027, 1, 2),
            quantity_sold: 15,
            price_per_bird: dec("120.00"),
            notes: "legacy log".to_string(),
        }),
    )
    .await
    .expect("legacy log insert");
    // Logging a legacy bird sale must not move live stock or append a ledger
    // movement; batch_sales is the only physical sale writer.
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    assert!(movements(&db, 20).await.is_empty());
}

#[tokio::test]
async fn chick_allocation_rejects_fractional_lines_that_sum_to_whole() {
    let db = test_db().await;
    db.execute_unprepared(
        "INSERT INTO batch_requirements (requirement_id, batch_id, line_id, supervisor_id, item_code, quantity, status, request_date) VALUES
            (9, 20, 1, 5, 'CHICK1', 5, 'pending', '2027-01-02');
         INSERT INTO stock_receipts (lot_id, purchase_id, item_code, received_qty, remaining_qty, unit_cost, received_date, supplier) VALUES
            (2, 1, 'CHICK1', 5, 5, 10.00, '2027-01-01', NULL);",
    )
    .await
    .unwrap();
    let status = approve_batch_requirement_handler(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(ApprovePayload {
            requirement_id: 9,
            lines: vec![
                AllocateLine {
                    lot_id: 1,
                    qty: dec("2.5"),
                },
                AllocateLine {
                    lot_id: 2,
                    qty: dec("2.5"),
                },
            ],
            allocation_date: date(2027, 1, 2),
            allocated_by: 42,
        }),
    )
    .await
    .into_response()
    .status();
    assert_ne!(status, axum::http::StatusCode::OK);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    assert!(movements(&db, 20).await.is_empty());
    let req = batch_requirements::Entity::find_by_id(9)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        req.status,
        entity::sea_orm_active_enums::RequirementStatus::Pending
    );
    // Inventory and lots untouched.
    assert_eq!(
        entity::inventory::Entity::find_by_id("CHICK1".to_string())
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .current_qty,
        dec("100")
    );
}

#[tokio::test]
async fn create_batch_rejects_fractional_fifo_lot_and_rolls_back() {
    let db = test_db().await;
    db.execute_unprepared("UPDATE stock_receipts SET remaining_qty = 10.5 WHERE lot_id = 1;")
        .await
        .unwrap();
    let before = batches::Entity::find().all(&db).await.unwrap().len();
    let err = create_batch(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateBatch {
            line_id: 1,
            supervisor_id: 5,
            farmer_id: 1,
            start_date: date(2027, 1, 1),
            end_date: date(2027, 1, 10),
            initial_bird_count: 10,
            chick_item_code: vec!["CHICK1".to_string()],
            created_by: 42,
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err, axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(
        batches::Entity::find().all(&db).await.unwrap().len(),
        before
    );
    assert_eq!(
        entity::inventory::Entity::find_by_id("CHICK1".to_string())
            .one(&db)
            .await
            .unwrap()
            .unwrap()
            .current_qty,
        dec("100")
    );
}

#[tokio::test]
async fn stale_requirement_cannot_be_approved_or_declined_twice() {
    let db = test_db().await;
    db.execute_unprepared(
        "INSERT INTO batch_requirements (requirement_id, batch_id, line_id, supervisor_id, item_code, quantity, status, request_date) VALUES
            (10, 20, 1, 5, 'CHICK1', 5, 'pending', '2027-01-02');",
    )
    .await
    .unwrap();
    // Approve first.
    let ok = approve_batch_requirement_handler(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(ApprovePayload {
            requirement_id: 10,
            lines: vec![AllocateLine {
                lot_id: 1,
                qty: dec("5"),
            }],
            allocation_date: date(2027, 1, 2),
            allocated_by: 42,
        }),
    )
    .await
    .into_response()
    .status();
    assert_eq!(ok, axum::http::StatusCode::OK);
    // Late decline must not overwrite accepted.
    let decline = crate::handlers::batch_requirements::decline_batch_requirement_handler(
        axum::extract::Path(10),
        State(db.clone()),
    )
    .await
    .into_response()
    .status();
    assert_eq!(decline, axum::http::StatusCode::BAD_REQUEST);
    let req = batch_requirements::Entity::find_by_id(10)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        req.status,
        entity::sea_orm_active_enums::RequirementStatus::Accept
    );
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 105);
    assert_eq!(movements(&db, 20).await.len(), 1);
}

#[tokio::test]
async fn stock_return_uses_requirement_batch_when_line_batch_is_null() {
    let db = test_db().await;
    db.execute_unprepared(
        "INSERT INTO batch_requirements (requirement_id, batch_id, line_id, supervisor_id, item_code, quantity, status, request_date) VALUES
            (11, 20, 1, 5, 'CHICK1', 50, 'accept', '2027-01-01');
         INSERT INTO batch_allocations (allocation_id, requirement_id, allocated_qty, allocation_date, allocated_value, allocated_by) VALUES
            (2, 11, 50, '2027-01-01', 500, 42);
         INSERT INTO batch_allocation_lines (allocation_line_id, allocation_id, batch_id, lot_id, qty, unit_cost, line_value) VALUES
            (2, 2, NULL, 1, 50, 10, 500);",
    )
    .await
    .unwrap();
    let wrong = create_stock_return(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateStockReturn {
            allocation_line_id: 2,
            batch_id: 999,
            return_qty: dec("5"),
            unit_cost: dec("10"),
            return_value: dec("0"),
            return_date: date(2027, 1, 3),
        }),
    )
    .await
    .into_response();
    assert_eq!(wrong.status(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    assert!(stock_returns::Entity::find()
        .all(&db)
        .await
        .unwrap()
        .is_empty());

    let ok = create_stock_return(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateStockReturn {
            allocation_line_id: 2,
            batch_id: 20,
            return_qty: dec("5"),
            unit_cost: dec("10"),
            return_value: dec("0"),
            return_date: date(2027, 1, 3),
        }),
    )
    .await
    .into_response();
    assert_eq!(ok.status(), axum::http::StatusCode::CREATED);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 95);
}

#[tokio::test]
async fn feed_allocation_and_return_are_not_blocked_by_missing_bird_reconciliation() {
    let db = test_db().await;
    db.execute_unprepared(
        "UPDATE batches SET bird_ledger_reconciled_at = NULL, bird_ledger_opening_count = NULL WHERE batch_id = 20;
         INSERT INTO stock_receipts (lot_id, purchase_id, item_code, received_qty, remaining_qty, unit_cost, received_date, supplier) VALUES
            (3, 1, 'FEED1', 100, 100, 10.00, '2027-01-01', NULL);
         INSERT INTO batch_requirements (requirement_id, batch_id, line_id, supervisor_id, item_code, quantity, status, request_date) VALUES
            (12, 20, 1, 5, 'FEED1', 10, 'pending', '2027-01-02'),
            (13, 20, 1, 5, 'FEED1', 10, 'accept', '2027-01-01');
         INSERT INTO batch_allocations (allocation_id, requirement_id, allocated_qty, allocation_date, allocated_value, allocated_by) VALUES
            (3, 13, 10, '2027-01-01', 100, 42);
         INSERT INTO batch_allocation_lines (allocation_line_id, allocation_id, batch_id, lot_id, qty, unit_cost, line_value) VALUES
            (3, 3, 20, 3, 10, 10, 100);
         UPDATE stock_receipts SET remaining_qty = 90 WHERE lot_id = 3;",
    )
    .await
    .unwrap();
    let approved = approve_batch_requirement_handler(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(ApprovePayload {
            requirement_id: 12,
            lines: vec![AllocateLine {
                lot_id: 3,
                qty: dec("10"),
            }],
            allocation_date: date(2027, 1, 2),
            allocated_by: 42,
        }),
    )
    .await
    .into_response();
    assert_eq!(approved.status(), axum::http::StatusCode::OK);
    let returned = create_stock_return(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateStockReturn {
            allocation_line_id: 3,
            batch_id: 20,
            return_qty: dec("1.5"),
            unit_cost: dec("10"),
            return_value: dec("0"),
            return_date: date(2027, 1, 3),
        }),
    )
    .await
    .into_response();
    assert_eq!(returned.status(), axum::http::StatusCode::CREATED);
    // Bird stock was not touched and batch remains unreconciled.
    let batch = batch_row(&db, 20).await;
    assert_eq!(batch.current_bird_count, 100);
    assert!(batch.bird_ledger_reconciled_at.is_none());
    assert!(movements(&db, 20).await.is_empty());
}

#[tokio::test]
async fn manual_additions_and_deaths_are_both_preserved_and_reversed_once() {
    let db = test_db().await;
    db.execute_unprepared(
        "INSERT INTO batch_closure_summary (id, batch_id, start_date, end_date, initial_chicken_count, available_chicken_count, revenue, gross_profit) VALUES
            (1, 20, '2027-01-01', '2027-01-07', 100, 100, 0, 0);",
    )
    .await
    .unwrap();
    let mixed = create_bird_count_history(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateBirdCountHistory {
            batch_id: 20,
            record_date: date(2027, 1, 2),
            deaths: 5,
            additions: 5,
            notes: Some("equal addition and death".to_string()),
        }),
    )
    .await
    .expect("mixed record")
    .0;
    // Equal additions/deaths net to zero but both movements are preserved.
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    let mv = movements(&db, 20).await;
    assert_eq!(mv.len(), 2);
    assert!(mv
        .iter()
        .any(|m| m.movement_type == "addition" && m.qty_change == 5));
    assert!(mv
        .iter()
        .any(|m| m.movement_type == "mortality" && m.qty_change == -5));
    let summary = batch_closure_summary::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(summary.available_chicken_count, 100);

    // Summary stock syncs on manual addition/mortality too.
    let addition = create_bird_count_history(
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(CreateBirdCountHistory {
            batch_id: 20,
            record_date: date(2027, 1, 3),
            deaths: 0,
            additions: 10,
            notes: None,
        }),
    )
    .await
    .expect("addition")
    .0;
    let summary = batch_closure_summary::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(summary.available_chicken_count, 110);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 110);

    delete_bird_count_history(
        State(db.clone()),
        Path(mixed.record_id),
        Extension("42".to_string()),
    )
    .await
    .expect("reverse mixed");
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 110);
    let mv = movements(&db, 20).await;
    assert_eq!(
        mv.iter()
            .filter(|m| m.movement_type == "addition_reversal")
            .count(),
        1
    );
    assert_eq!(
        mv.iter()
            .filter(|m| m.movement_type == "mortality_reversal")
            .count(),
        1
    );
    // Delete again cannot double-reverse either movement.
    let again = delete_bird_count_history(
        State(db.clone()),
        Path(mixed.record_id),
        Extension("42".to_string()),
    )
    .await;
    assert!(again.is_err());
    assert_eq!(movements(&db, 20).await.len(), mv.len());

    // Deleting the addition reverses it once and summary follows.
    delete_bird_count_history(
        State(db.clone()),
        Path(addition.record_id),
        Extension("42".to_string()),
    )
    .await
    .expect("reverse addition");
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
    let summary = batch_closure_summary::Entity::find_by_id(1)
        .one(&db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(summary.available_chicken_count, 100);
}

#[tokio::test]
async fn bird_mutation_routes_reject_trader_roles_without_scoping_unrelated_routes() {
    use axum::body::Body;
    use axum::http::{Method, Request};
    use entity::sea_orm_active_enums::UserRole;
    use tower::ServiceExt;

    let db = test_db().await;
    let insert_app = crate::routes::inserts::insert_routes().with_state(db.clone());
    let delete_app = crate::routes::deletes::delete_routes().with_state(db.clone());

    let bird_posts = [
        "/batches",
        "/batch_requirements",
        "/batch_allocations",
        "/bird_count_history",
        "/bird_sell_history",
        "/batch_sales",
        "/stock_returns",
        "/batch_closure_summary",
    ];
    for path in bird_posts {
        let req = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header("content-type", "application/json")
            .extension(UserRole::Trader)
            .extension("1".to_string())
            .body(Body::from("{}"))
            .unwrap();
        let res = insert_app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            axum::http::StatusCode::FORBIDDEN,
            "path {}",
            path
        );
    }

    for path in ["/stock_returns/1", "/bird_count_history/1"] {
        let req = Request::builder()
            .method(Method::DELETE)
            .uri(path)
            .extension(UserRole::Trader)
            .extension("1".to_string())
            .body(Body::empty())
            .unwrap();
        let res = delete_app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            res.status(),
            axum::http::StatusCode::FORBIDDEN,
            "path {}",
            path
        );
    }

    // Unrelated legacy insert route is intentionally not role-wrapped by this
    // change; a trader request must not be rejected by our bird role layer.
    let req = Request::builder()
        .method(Method::POST)
        .uri("/items")
        .header("content-type", "application/json")
        .extension(UserRole::Trader)
        .extension("1".to_string())
        .body(Body::from("{}"))
        .unwrap();
    let res = insert_app.oneshot(req).await.unwrap();
    assert_ne!(res.status(), axum::http::StatusCode::FORBIDDEN);

    // Route-id approve endpoint rejects payload/route mismatch before any DB write.
    let mismatch = crate::handlers::batch_requirements::approve_batch_requirement_by_id_handler(
        axum::extract::Path(99),
        State(db.clone()),
        Extension("42".to_string()),
        axum::Json(ApprovePayload {
            requirement_id: 1,
            lines: vec![AllocateLine {
                lot_id: 1,
                qty: dec("5"),
            }],
            allocation_date: date(2027, 1, 2),
            allocated_by: 42,
        }),
    )
    .await
    .into_response();
    assert_eq!(mismatch.status(), axum::http::StatusCode::BAD_REQUEST);
    assert_eq!(batch_row(&db, 20).await.current_bird_count, 100);
}
