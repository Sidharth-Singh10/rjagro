use chrono::{DateTime, FixedOffset, NaiveDate, NaiveTime};
use entity::sea_orm_active_enums::{BatchStatus, OrderStatus, UserRole};
use entity::{app_traders, batches, farms, orders, timeslots, users};
use sea_orm::prelude::Decimal;
use sea_orm::{
    ActiveModelTrait, ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend, Set,
    Statement,
};

pub fn ts() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap()
}

pub fn date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()
}

pub async fn test_db() -> DatabaseConnection {
    let mut opt = ConnectOptions::new("sqlite::memory:".to_string());
    opt.max_connections(1)
        .min_connections(1)
        .sqlx_logging(false);
    let db = Database::connect(opt).await.expect("sqlite test db");
    let schema = [
        r#"CREATE TABLE users (
            user_id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            email TEXT NOT NULL UNIQUE,
            password TEXT NOT NULL,
            phone TEXT,
            role TEXT NOT NULL,
            created_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE farms (
            farm_id INTEGER PRIMARY KEY,
            farmer_id INTEGER NOT NULL,
            code TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL,
            location TEXT,
            video_url TEXT,
            gmaps_url TEXT,
            created_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE app_traders (
            id INTEGER PRIMARY KEY,
            email TEXT NOT NULL UNIQUE,
            name TEXT NOT NULL,
            phone TEXT NOT NULL UNIQUE,
            credit_limit REAL,
            credit_terms_days INTEGER,
            linked_trader_id INTEGER,
            created_at TEXT NOT NULL,
            password_hash TEXT NOT NULL
        )"#,
        r#"CREATE TABLE timeslots (
            timeslot_id INTEGER PRIMARY KEY,
            batch_id INTEGER NOT NULL,
            slot_start TEXT NOT NULL,
            slot_end TEXT NOT NULL,
            created_at TEXT NOT NULL
        )"#,
        r#"CREATE TABLE batches (
            batch_id INTEGER PRIMARY KEY,
            line_id INTEGER NOT NULL,
            supervisor_id INTEGER NOT NULL,
            farmer_id INTEGER NOT NULL,
            start_date TEXT NOT NULL,
            end_date TEXT NOT NULL,
            initial_bird_count INTEGER NOT NULL,
            current_bird_count INTEGER NOT NULL, bird_ledger_opening_count INTEGER DEFAULT 100, bird_ledger_reconciled_at TEXT DEFAULT CURRENT_TIMESTAMP, bird_ledger_reconciled_by INTEGER,
            status TEXT,
            created_at TEXT NOT NULL,
            avg_body_weight REAL,
            activated_at TEXT,
            closed_at TEXT,
            farm_id INTEGER
        )"#,
        r#"CREATE TABLE orders (
            order_id INTEGER PRIMARY KEY,
            inquiry_number TEXT NOT NULL UNIQUE,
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
            created_at TEXT NOT NULL,
            weight_entered_at TEXT,
            confirmed_at TEXT,
            cancelled_at TEXT,
            rejected_at TEXT,
            expired_at TEXT
        )"#,
        r#"CREATE TABLE audit_log (
            audit_id INTEGER PRIMARY KEY AUTOINCREMENT,
            order_id INTEGER NOT NULL,
            actor_type TEXT NOT NULL,
            actor_id INTEGER NOT NULL,
            action TEXT NOT NULL,
            field_changed TEXT,
            old_value TEXT,
            new_value TEXT,
            created_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00+00:00'
        )"#,
        r#"CREATE TABLE batch_closure_summary (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            batch_id INTEGER NOT NULL,
            start_date TEXT NOT NULL,
            end_date TEXT NOT NULL,
            initial_chicken_count INTEGER NOT NULL,
            available_chicken_count INTEGER NOT NULL,
            revenue REAL NOT NULL DEFAULT 0,
            gross_profit REAL NOT NULL DEFAULT 0
        )"#,
        r#"CREATE TABLE batch_allocation_lines (
            allocation_line_id INTEGER PRIMARY KEY,
            allocation_id INTEGER NOT NULL,
            lot_id INTEGER NOT NULL,
            qty REAL NOT NULL,
            unit_cost REAL NOT NULL,
            line_value REAL NOT NULL,
            batch_id INTEGER
        )"#,
        r#"CREATE TABLE stock_returns (
            return_id INTEGER PRIMARY KEY,
            allocation_line_id INTEGER NOT NULL,
            batch_id INTEGER NOT NULL,
            return_qty REAL NOT NULL,
            unit_cost REAL NOT NULL,
            return_value REAL NOT NULL,
            return_date TEXT NOT NULL,
            created_at TEXT
        )"#,
        r#"CREATE TABLE batch_sales (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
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
            created_at TEXT NOT NULL,
            order_id INTEGER,
            sale_origin TEXT
        )"#,
        r#"CREATE TABLE batch_sale_voids (
            void_id INTEGER PRIMARY KEY, sale_id INTEGER, reason TEXT,
            voided_by INTEGER, voided_at TEXT, txn_group_id TEXT
        )"#,
    ];
    for sql in schema {
        db.execute(Statement::from_string(DbBackend::Sqlite, sql))
            .await
            .expect("create test schema");
    }
    db
}

pub async fn insert_reference_rows(db: &DatabaseConnection) {
    users::ActiveModel {
        user_id: Set(1),
        name: Set("Supervisor".to_string()),
        email: Set("sup@example.com".to_string()),
        password: Set("hash".to_string()),
        phone: Set(Some("9999999999".to_string())),
        role: Set(UserRole::Supervisor),
        created_at: Set(ts()),
    }
    .insert(db)
    .await
    .unwrap();

    farms::ActiveModel {
        farm_id: Set(1),
        farmer_id: Set(1),
        code: Set("F1".to_string()),
        name: Set("Test Farm".to_string()),
        location: Set(None),
        video_url: Set(None),
        gmaps_url: Set(None),
        created_at: Set(ts()),
    }
    .insert(db)
    .await
    .unwrap();

    app_traders::ActiveModel {
        id: Set(1),
        email: Set("trader@example.com".to_string()),
        name: Set("Trader".to_string()),
        phone: Set("8888888888".to_string()),
        credit_limit: Set(None),
        credit_terms_days: Set(None),
        linked_trader_id: Set(None),
        created_at: Set(ts()),
        password_hash: Set("hash".to_string()),
    }
    .insert(db)
    .await
    .unwrap();

    timeslots::ActiveModel {
        timeslot_id: Set(1),
        batch_id: Set(1),
        slot_start: Set(NaiveTime::from_hms_opt(9, 0, 0).unwrap()),
        slot_end: Set(NaiveTime::from_hms_opt(10, 0, 0).unwrap()),
        created_at: Set(ts()),
    }
    .insert(db)
    .await
    .unwrap();
}

pub async fn insert_batch(
    db: &DatabaseConnection,
    id: i32,
    status: BatchStatus,
    closed_at: Option<DateTime<FixedOffset>>,
) -> batches::Model {
    batches::ActiveModel {
        batch_id: Set(id),
        line_id: Set(1),
        supervisor_id: Set(1),
        farmer_id: Set(1),
        start_date: Set(date()),
        end_date: Set(date()),
        initial_bird_count: Set(100),
        current_bird_count: Set(100),
        bird_ledger_opening_count: Set(Some(100)),
        bird_ledger_reconciled_at: Set(Some(chrono::Utc::now().into())),
        bird_ledger_reconciled_by: Set(Some(7)),
        status: Set(Some(status)),
        created_at: Set(ts()),
        avg_body_weight: Set(Some(Decimal::from(2))),
        activated_at: Set(None),
        closed_at: Set(closed_at),
        farm_id: Set(Some(1)),
    }
    .insert(db)
    .await
    .unwrap()
}

pub async fn insert_order(
    db: &DatabaseConnection,
    id: i32,
    batch_id: i32,
    status: OrderStatus,
) -> orders::Model {
    let measured = status == OrderStatus::WeightEntered;
    orders::ActiveModel {
        order_id: Set(id),
        inquiry_number: Set(format!("INQ-{}", id)),
        trader_id: Set(1),
        batch_id: Set(batch_id),
        timeslot_id: Set(1),
        requested_weight: Set(Decimal::from(10)),
        status: Set(status),
        actual_weight: Set(measured.then(|| Decimal::from(9))),
        actual_birds: Set(measured.then_some(5)),
        entry_rate: Set(None),
        total_amount: Set(None),
        rejection_reason: Set(None),
        created_at: Set(ts()),
        weight_entered_at: Set(measured.then(ts)),
        confirmed_at: Set(None),
        cancelled_at: Set(None),
        rejected_at: Set(None),
        expired_at: Set(None),
    }
    .insert(db)
    .await
    .unwrap()
}
