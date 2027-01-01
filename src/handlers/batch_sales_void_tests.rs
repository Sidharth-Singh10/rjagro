//! Transactional void tests against a disposable PostgreSQL schema.
//!
//! These tests run only when `RJAGRO_TEST_DATABASE_URL` points at a test
//! database the caller is allowed to create/drop temporary schemas in. They
//! never touch a live/production database and do not run when the variable is
//! absent.

use std::sync::atomic::{AtomicU32, Ordering};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use chrono::{Duration, Utc};
use entity::sea_orm_active_enums::{PaymentType, UserRole};
use sea_orm::prelude::Decimal;
use sea_orm::{
    ConnectOptions, ConnectionTrait, Database, DatabaseConnection, DbBackend, Statement,
};

use crate::handlers::batch_sales::void_batch_sale;
use crate::handlers::inserts::create_batch_closure_summary;
use crate::handlers::trader_app::credit_summary_handler;
use crate::handlers::trader_ledger::{trader_ledger_handler, trader_statement_handler};
use crate::models::{
    CreateBatchSale, CreateBatchClosureSummary, LedgerStatementQuery, VoidBatchSalePayload,
};

static NEXT_SCHEMA: AtomicU32 = AtomicU32::new(1);

const SETUP_DDL: &[&str] = &[
    "CREATE TYPE order_status AS ENUM ('PENDING','WEIGHT_ENTERED','CONFIRMED','CANCELLED_BY_TRADER','REJECTED_BY_SUPERVISOR','EXPIRED','REVERSED')",
    "CREATE TYPE ledger_entry_type AS ENUM ('debit','payment','reversal')",
    "CREATE TYPE payment_type AS ENUM ('CASH','PAYABLE','RECEIVABLE')",
    "CREATE TYPE payment_mode AS ENUM ('cash','bank')",
    "CREATE TYPE ledger_account_type AS ENUM ('asset','liability','equity','revenue','expense')",
    "CREATE TYPE batch_status AS ENUM ('open','closed','live')",
    "CREATE TYPE user_role AS ENUM ('admin','supervisor','accountant','trader')",
    r#"CREATE TABLE users (
        user_id serial PRIMARY KEY,
        name varchar(100) NOT NULL,
        email varchar(100) NOT NULL UNIQUE,
        password varchar(100) NOT NULL,
        phone varchar(15),
        role user_role NOT NULL DEFAULT 'admin',
        created_at timestamptz NOT NULL DEFAULT now()
    )"#,
    r#"CREATE TABLE batches (
        batch_id serial PRIMARY KEY,
        line_id integer NOT NULL DEFAULT 1,
        supervisor_id integer NOT NULL DEFAULT 1,
        farmer_id integer NOT NULL DEFAULT 1,
        start_date date NOT NULL DEFAULT CURRENT_DATE,
        end_date date NOT NULL DEFAULT CURRENT_DATE,
        initial_bird_count integer NOT NULL DEFAULT 100,
        current_bird_count integer NOT NULL DEFAULT 100,
        status batch_status DEFAULT 'open',
        created_at timestamptz NOT NULL DEFAULT now(),
        avg_body_weight numeric(10,2),
        activated_at timestamptz,
        closed_at timestamptz,
        farm_id integer
    )"#,
    r#"CREATE TABLE app_traders (
        id serial PRIMARY KEY,
        email varchar NOT NULL UNIQUE,
        name varchar NOT NULL,
        phone varchar NOT NULL UNIQUE,
        credit_limit numeric,
        credit_terms_days integer,
        linked_trader_id integer,
        created_at timestamptz NOT NULL DEFAULT now(),
        password_hash varchar NOT NULL
    )"#,
    r#"CREATE TABLE orders (
        order_id serial PRIMARY KEY,
        inquiry_number varchar NOT NULL UNIQUE,
        trader_id integer NOT NULL,
        batch_id integer NOT NULL,
        timeslot_id integer NOT NULL DEFAULT 1,
        requested_weight numeric(12,2) NOT NULL,
        status order_status NOT NULL DEFAULT 'PENDING',
        actual_weight numeric(12,2),
        actual_birds integer,
        entry_rate numeric(12,2),
        total_amount numeric(18,2),
        rejection_reason text,
        created_at timestamptz NOT NULL DEFAULT now(),
        weight_entered_at timestamptz,
        confirmed_at timestamptz,
        cancelled_at timestamptz,
        rejected_at timestamptz,
        expired_at timestamptz
    )"#,
    r#"CREATE TABLE batch_sales (
        id serial PRIMARY KEY,
        item_code text NOT NULL,
        batch_id integer NOT NULL,
        trader_id integer NOT NULL,
        app_trader_id integer,
        avg_weight numeric NOT NULL,
        rate numeric NOT NULL,
        quantity numeric NOT NULL,
        value numeric NOT NULL,
        created_at timestamptz NOT NULL DEFAULT now(),
        payment_type payment_type NOT NULL DEFAULT 'CASH',
        sale_date date NOT NULL DEFAULT CURRENT_DATE,
        order_id integer UNIQUE,
        sale_origin varchar(20)
    )"#,
    r#"CREATE TABLE batch_closure_summary (
        id serial PRIMARY KEY,
        batch_id integer NOT NULL,
        start_date date NOT NULL,
        end_date date NOT NULL,
        initial_chicken_count integer NOT NULL,
        available_chicken_count integer NOT NULL,
        revenue numeric(12,2) NOT NULL DEFAULT 0,
        gross_profit numeric(12,2) NOT NULL DEFAULT 0
    )"#,
    r#"CREATE TABLE ledger_accounts (
        account_id serial PRIMARY KEY,
        name varchar NOT NULL,
        account_type ledger_account_type NOT NULL,
        current_balance numeric(18,2) NOT NULL DEFAULT 0,
        created_at timestamptz NOT NULL DEFAULT now()
    )"#,
    r#"CREATE TABLE ledger_entries (
        entry_id serial PRIMARY KEY,
        account_id integer NOT NULL,
        debit numeric(18,2),
        credit numeric(18,2),
        txn_date date NOT NULL,
        reference_table varchar,
        reference_id integer,
        narration text,
        txn_group_id uuid NOT NULL,
        created_at timestamptz NOT NULL DEFAULT now(),
        created_by integer
    )"#,
    r#"CREATE TABLE trader_ledger_entries (
        id serial PRIMARY KEY,
        trader_id integer NOT NULL,
        order_id integer,
        batch_sale_id integer,
        type ledger_entry_type NOT NULL,
        amount numeric(18,2) NOT NULL,
        payment_mode payment_mode,
        screenshot_url text,
        created_at timestamptz NOT NULL DEFAULT now()
    )"#,
    "CREATE UNIQUE INDEX uq_trader_ledger_entries_sale_type ON trader_ledger_entries (batch_sale_id, type) WHERE batch_sale_id IS NOT NULL",
    r#"CREATE TABLE batch_sale_voids (
        void_id serial PRIMARY KEY,
        sale_id integer NOT NULL UNIQUE,
        reason text NOT NULL CHECK (btrim(reason) <> ''),
        voided_by integer NOT NULL,
        voided_at timestamptz NOT NULL DEFAULT now(),
        txn_group_id uuid NOT NULL UNIQUE
    )"#,
    r#"CREATE TABLE audit_log (
        audit_id serial PRIMARY KEY,
        order_id integer NOT NULL,
        actor_type varchar(20) NOT NULL,
        actor_id integer NOT NULL,
        action varchar(100) NOT NULL,
        field_changed varchar(100),
        old_value text,
        new_value text,
        created_at timestamptz NOT NULL DEFAULT now()
    )"#,
    r#"CREATE TABLE batch_allocation_lines (
        allocation_line_id serial PRIMARY KEY,
        allocation_id integer NOT NULL DEFAULT 1,
        batch_id integer,
        lot_id integer NOT NULL DEFAULT 1,
        qty numeric NOT NULL DEFAULT 0,
        unit_cost numeric NOT NULL DEFAULT 0,
        line_value numeric NOT NULL DEFAULT 0
    )"#,
    r#"CREATE TABLE stock_returns (
        return_id serial PRIMARY KEY,
        allocation_line_id integer NOT NULL DEFAULT 1,
        batch_id integer NOT NULL,
        return_qty numeric(12,2) NOT NULL DEFAULT 0,
        unit_cost numeric(12,2) NOT NULL DEFAULT 0,
        return_value numeric(12,2) NOT NULL DEFAULT 0,
        return_date date NOT NULL DEFAULT CURRENT_DATE,
        created_at timestamptz NOT NULL DEFAULT now()
    )"#,
];

struct TestDb {
    db: DatabaseConnection,
    admin: DatabaseConnection,
    schema: String,
}

impl TestDb {
    async fn cleanup(self) {
        let _ = self
            .admin
            .execute_unprepared(&format!("DROP SCHEMA IF EXISTS \"{}\" CASCADE", self.schema))
            .await;
    }
}

fn test_database_url() -> Option<String> {
    match std::env::var("RJAGRO_TEST_DATABASE_URL") {
        Ok(url) if !url.trim().is_empty() => Some(url),
        _ => None,
    }
}

async fn setup() -> Option<TestDb> {
    let Some(url) = test_database_url() else {
        eprintln!("skipping transactional void test: RJAGRO_TEST_DATABASE_URL is not set");
        return None;
    };
    let database_name = url
        .rsplit('/')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");
    assert!(
        database_name.to_ascii_lowercase().contains("test"),
        "refusing to run void tests against non-test database '{database_name}'"
    );
    let admin = Database::connect(&url)
        .await
        .expect("connect test admin database");
    let schema = format!(
        "rjagro_void_test_{}_{}",
        std::process::id(),
        NEXT_SCHEMA.fetch_add(1, Ordering::SeqCst)
    );
    admin
        .execute_unprepared(&format!("CREATE SCHEMA \"{schema}\""))
        .await
        .expect("create isolated test schema");

    let mut opt = ConnectOptions::new(url);
    opt.set_schema_search_path(schema.clone())
        .max_connections(5)
        .sqlx_logging(false);
    let db = Database::connect(opt)
        .await
        .expect("connect isolated test schema");
    for stmt in SETUP_DDL {
        db.execute_unprepared(stmt)
            .await
            .unwrap_or_else(|e| panic!("test schema DDL failed: {e}\n{stmt}"));
    }
    Some(TestDb { db, admin, schema })
}

async fn exec(db: &DatabaseConnection, sql: &str) {
    db.execute_unprepared(sql)
        .await
        .unwrap_or_else(|e| panic!("SQL failed: {e}\n{sql}"));
}

async fn query_i64(db: &DatabaseConnection, sql: &str) -> i64 {
    let row = db
        .query_one(Statement::from_string(DbBackend::Postgres, sql.to_string()))
        .await
        .unwrap_or_else(|e| panic!("query failed: {e}\n{sql}"))
        .unwrap_or_else(|| panic!("query returned no row: {sql}"));
    row.try_get::<i64>("", "v")
        .or_else(|_| row.try_get::<i32>("", "v").map(i64::from))
        .expect("decode integer")
}

async fn query_decimal(db: &DatabaseConnection, sql: &str) -> Decimal {
    let row = db
        .query_one(Statement::from_string(DbBackend::Postgres, sql.to_string()))
        .await
        .unwrap_or_else(|e| panic!("query failed: {e}\n{sql}"))
        .unwrap_or_else(|| panic!("query returned no row: {sql}"));
    row.try_get("", "v").expect("decode decimal")
}

async fn query_text(db: &DatabaseConnection, sql: &str) -> String {
    let row = db
        .query_one(Statement::from_string(DbBackend::Postgres, sql.to_string()))
        .await
        .unwrap_or_else(|e| panic!("query failed: {e}\n{sql}"))
        .unwrap_or_else(|| panic!("query returned no row: {sql}"));
    row.try_get("", "v").expect("decode text")
}

async fn seed_base(db: &DatabaseConnection) {
    exec(
        db,
        "INSERT INTO users (user_id, name, email, password, role)
         VALUES (1, 'Admin', 'admin@test', 'x', 'admin')",
    )
    .await;
    exec(
        db,
        "INSERT INTO batches (batch_id, line_id, supervisor_id, farmer_id)
         VALUES (1, 1, 1, 1)",
    )
    .await;
    exec(
        db,
        "INSERT INTO app_traders (id, email, name, phone, credit_limit, credit_terms_days, linked_trader_id, password_hash)
         VALUES (1, 'trader@test', 'Trader', '9999999999', 1000, 30, 10, 'x')",
    )
    .await;
    exec(
        db,
        "INSERT INTO ledger_accounts (account_id, name, account_type, current_balance)
         VALUES (101, 'Cash', 'asset', 0),
                (108, 'Revenue', 'revenue', 0),
                (110, 'Receivable', 'asset', 0)",
    )
    .await;
}

async fn seed_confirmed_order_sale(db: &DatabaseConnection) {
    exec(
        db,
        "INSERT INTO orders (
            order_id, inquiry_number, trader_id, batch_id, timeslot_id,
            requested_weight, status, actual_weight, actual_birds, entry_rate,
            total_amount, created_at, confirmed_at, weight_entered_at
         ) VALUES (
            1, 'INQ-1', 1, 1, 1,
            50, 'CONFIRMED', 50, 10, 10,
            500, now() - interval '3 days', now() - interval '2 days', now() - interval '2 days'
         )",
    )
    .await;
    exec(
        db,
        "INSERT INTO batch_sales (
            id, item_code, batch_id, trader_id, app_trader_id,
            avg_weight, rate, quantity, value, payment_type, sale_date, created_at, order_id, sale_origin
         ) VALUES (
            1, 'DC101', 1, 10, 1,
            5, 10, 10, 500, 'RECEIVABLE', (now() - interval '2 days')::date, now() - interval '2 days', 1, 'ORDER'
         )",
    )
    .await;
    exec(
        db,
        "INSERT INTO batch_closure_summary (
            batch_id, start_date, end_date, initial_chicken_count,
            available_chicken_count, revenue, gross_profit
         ) VALUES (1, CURRENT_DATE - 30, CURRENT_DATE, 100, 90, 500, 500)",
    )
    .await;
    exec(
        db,
        "INSERT INTO ledger_entries (
            account_id, debit, credit, txn_date, reference_table, reference_id,
            narration, txn_group_id, created_at, created_by
         ) VALUES
            (110, 500, NULL, (now() - interval '2 days')::date, 'batch_sales', 1,
             'Sale', '00000000-0000-0000-0000-000000000001', now() - interval '2 days', 1),
            (108, NULL, 500, (now() - interval '2 days')::date, 'batch_sales', 1,
             'Revenue', '00000000-0000-0000-0000-000000000001', now() - interval '2 days', 1)",
    )
    .await;
    exec(
        db,
        "UPDATE ledger_accounts SET current_balance = 500 WHERE account_id IN (108, 110)",
    )
    .await;
}

fn void_payload(reason: &str) -> Json<VoidBatchSalePayload> {
    Json(VoidBatchSalePayload {
        reason: reason.to_string(),
    })
}

#[tokio::test]
async fn void_order_sale_preserves_statement_and_restores_stock_once() {
    let Some(test) = setup().await else { return; };
    let db = test.db.clone();
    seed_base(&db).await;
    seed_confirmed_order_sale(&db).await;

    // Existing payment must survive the void as available credit.
    exec(
        &db,
        "INSERT INTO trader_ledger_entries (trader_id, order_id, batch_sale_id, type, amount, payment_mode)
         VALUES (1, 1, NULL, 'payment', 200, 'cash')",
    )
    .await;

    let voided = void_batch_sale(
        State(db.clone()),
        Path(1),
        Extension("1".to_string()),
        Extension(UserRole::Admin),
        void_payload("duplicate order"),
    )
    .await
    .expect("first void succeeds");
    assert_eq!(voided.sale_id, 1);

    assert_eq!(
        query_text(&db, "SELECT status::text AS v FROM orders WHERE order_id = 1").await,
        "REVERSED"
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM audit_log
             WHERE order_id = 1 AND action = 'sale_voided' AND actor_id = 1
               AND old_value = 'CONFIRMED' AND new_value = 'REVERSED'",
        )
        .await,
        1
    );
    assert_eq!(
        query_i64(&db, "SELECT COUNT(*)::bigint AS v FROM batch_sale_voids").await,
        1
    );
    // Original journal rows stay; inverse group is balanced and linked to void.
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM ledger_entries
             WHERE reference_table = 'batch_sales' AND reference_id = 1",
        )
        .await,
        2
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM ledger_entries
             WHERE reference_table = 'batch_sale_voids'",
        )
        .await,
        2
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT COALESCE(SUM(debit),0) AS v FROM ledger_entries
             WHERE reference_table = 'batch_sale_voids'",
        )
        .await,
        Decimal::from(500)
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT COALESCE(SUM(credit),0) AS v FROM ledger_entries
             WHERE reference_table = 'batch_sale_voids'",
        )
        .await,
        Decimal::from(500)
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT current_balance AS v FROM ledger_accounts WHERE account_id = 110",
        )
        .await,
        Decimal::ZERO
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT current_balance AS v FROM ledger_accounts WHERE account_id = 108",
        )
        .await,
        Decimal::ZERO
    );
    // Stock/revenue/profit restored once.
    assert_eq!(
        query_i64(
            &db,
            "SELECT available_chicken_count AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        100
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT revenue AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        Decimal::ZERO
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT gross_profit AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        Decimal::ZERO
    );
    // Payment preserved, no manual reversal row for order-derived sale.
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM trader_ledger_entries
             WHERE trader_id = 1 AND type = 'payment' AND amount = 200",
        )
        .await,
        1
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM trader_ledger_entries
             WHERE batch_sale_id IS NOT NULL",
        )
        .await,
        0
    );

    // Second void is rejected and changes nothing.
    let second = void_batch_sale(
        State(db.clone()),
        Path(1),
        Extension("1".to_string()),
        Extension(UserRole::Admin),
        void_payload("repeat"),
    )
    .await;
    assert!(matches!(second, Err(StatusCode::CONFLICT)));
    assert_eq!(
        query_i64(&db, "SELECT COUNT(*)::bigint AS v FROM batch_sale_voids").await,
        1
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM ledger_entries
             WHERE reference_table = 'batch_sale_voids'",
        )
        .await,
        2
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT available_chicken_count AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        100
    );

    // App ledger keeps the original debit, adds reversal on actual void date,
    // and preserves payment as credit.
    let Json(ledger) = trader_ledger_handler(
        State(db.clone()),
        Path(1),
        Extension("1".to_string()),
        Extension(UserRole::Admin),
    )
    .await
    .expect("read trader ledger");
    assert_eq!(ledger.total_debits, Decimal::ZERO);
    assert_eq!(ledger.total_payments, Decimal::from(200));
    assert_eq!(ledger.balance, Decimal::from(-200));
    assert_eq!(
        ledger
            .entries
            .iter()
            .filter(|e| e.entry_type == "debit")
            .count(),
        1
    );
    assert_eq!(
        ledger
            .entries
            .iter()
            .filter(|e| e.entry_type == "reversal")
            .count(),
        1
    );
    assert_eq!(
        ledger
            .entries
            .iter()
            .filter(|e| e.entry_type == "payment")
            .count(),
        1
    );

    // Pre-void statement still shows the original order debit.
    let before_void = (Utc::now() - Duration::days(1)).date_naive();
    let Json(statement) = trader_statement_handler(
        State(db.clone()),
        Path(1),
        Query(LedgerStatementQuery {
            from: None,
            to: Some(before_void),
        }),
        Extension("1".to_string()),
        Extension(UserRole::Admin),
    )
    .await
    .expect("read pre-void statement");
    assert_eq!(statement.total_debits, Decimal::from(500));
    assert_eq!(
        statement
            .entries
            .iter()
            .filter(|e| e.entry_type == "reversal")
            .count(),
        0
    );
    assert_eq!(
        statement
            .entries
            .iter()
            .filter(|e| e.entry_type == "debit")
            .count(),
        1
    );

    // Re-closing a batch whose only sale is voided must not restore a stale
    // payload revenue.
    let _ = create_batch_closure_summary(
        State(db.clone()),
        Json(CreateBatchClosureSummary {
            batch_id: 1,
            start_date: (Utc::now() - Duration::days(30)).date_naive(),
            end_date: Utc::now().date_naive(),
            initial_chicken_count: 100,
            available_chicken_count: 100,
            revenue: Decimal::from(999),
        }),
    )
    .await
    .expect("re-close summary");
    assert_eq!(
        query_decimal(
            &db,
            "SELECT revenue AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        Decimal::ZERO
    );

    test.cleanup().await;
}

#[tokio::test]
async fn void_direct_app_sale_reverses_debit_and_keeps_payment_credit() {
    let Some(test) = setup().await else { return; };
    let db = test.db.clone();
    seed_base(&db).await;
    exec(
        &db,
        "INSERT INTO batch_closure_summary (
            batch_id, start_date, end_date, initial_chicken_count,
            available_chicken_count, revenue, gross_profit
         ) VALUES (1, CURRENT_DATE - 30, CURRENT_DATE, 100, 100, 0, 0)",
    )
    .await;

    let Json(sale) = crate::handlers::batch_sales::create_batch_sale(
        State(db.clone()),
        Json(CreateBatchSale {
            item_code: "DC101".to_string(),
            batch_id: 1,
            trader_id: 0,
            // 10.01 × 49.95 = 499.9995: both sale and journal must store 500.00.
            avg_weight: Decimal::new(1001, 2),
            rate: Decimal::new(4995, 2),
            quantity: Decimal::from(4),
            payment_type: PaymentType::Receivable,
            created_by: 1,
            app_trader_id: Some(1),
            sale_date: Utc::now().date_naive(),
        }),
    )
    .await
    .expect("create direct app sale");
    assert_eq!(sale.value, Decimal::from(500));
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM trader_ledger_entries
             WHERE batch_sale_id = 1 AND type = 'debit' AND amount = 500",
        )
        .await,
        1
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT available_chicken_count AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        96
    );

    // Existing receipt is preserved and becomes credit after the void.
    exec(
        &db,
        "INSERT INTO trader_ledger_entries (trader_id, type, amount, payment_mode)
         VALUES (1, 'payment', 200, 'cash')",
    )
    .await;

    // Simulate app-account link drift/unlink after the explicit direct sale.
    exec(&db, "UPDATE app_traders SET linked_trader_id = NULL WHERE id = 1").await;

    let _ = void_batch_sale(
        State(db.clone()),
        Path(sale.id),
        Extension("1".to_string()),
        Extension(UserRole::Admin),
        void_payload("wrong buyer"),
    )
    .await
    .expect("void direct sale");

    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM trader_ledger_entries
             WHERE batch_sale_id = 1 AND type = 'debit' AND amount = 500",
        )
        .await,
        1
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM trader_ledger_entries
             WHERE batch_sale_id = 1 AND type = 'reversal' AND amount = 500",
        )
        .await,
        1
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM trader_ledger_entries
             WHERE type = 'payment' AND amount = 200",
        )
        .await,
        1
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT available_chicken_count AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        100
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT revenue AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        Decimal::ZERO
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT current_balance AS v FROM ledger_accounts WHERE account_id = 110",
        )
        .await,
        Decimal::ZERO
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT current_balance AS v FROM ledger_accounts WHERE account_id = 108",
        )
        .await,
        Decimal::ZERO
    );

    let Json(summary) = credit_summary_handler(
        State(db.clone()),
        Extension("1".to_string()),
    )
    .await
    .expect("credit summary");
    assert_eq!(summary.total_dues, Decimal::from(-200));
    assert_eq!(summary.total_paid, Decimal::from(200));
    assert_eq!(summary.remaining_credit, Some(Decimal::from(1200)));

    let Json(ledger) = trader_ledger_handler(
        State(db.clone()),
        Path(1),
        Extension("1".to_string()),
        Extension(UserRole::Admin),
    )
    .await
    .expect("ledger after direct void");
    assert_eq!(ledger.total_debits, Decimal::ZERO);
    assert_eq!(ledger.total_payments, Decimal::from(200));
    assert_eq!(ledger.balance, Decimal::from(-200));
    assert_eq!(
        ledger
            .entries
            .iter()
            .filter(|e| e.entry_type == "reversal")
            .count(),
        1
    );

    let second = void_batch_sale(
        State(db.clone()),
        Path(sale.id),
        Extension("1".to_string()),
        Extension(UserRole::Admin),
        void_payload("repeat"),
    )
    .await;
    assert!(matches!(second, Err(StatusCode::CONFLICT)));
    test.cleanup().await;
}

#[tokio::test]
async fn failed_void_rolls_back_void_journal_balance_order_and_audit() {
    let Some(test) = setup().await else { return; };
    let db = test.db.clone();
    seed_base(&db).await;
    seed_confirmed_order_sale(&db).await;
    exec(
        &db,
        "INSERT INTO trader_ledger_entries (trader_id, order_id, type, amount, payment_mode)
         VALUES (1, 1, 'payment', 200, 'cash')",
    )
    .await;

    // Force a failure at the very end of the transaction (summary update),
    // after void/journal/account/order/audit writes have been issued.
    exec(
        &db,
        "CREATE FUNCTION fail_summary_update() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'forced summary failure'; END $$",
    )
    .await;
    exec(
        &db,
        "CREATE TRIGGER fail_summary_update BEFORE UPDATE ON batch_closure_summary
         FOR EACH ROW EXECUTE FUNCTION fail_summary_update()",
    )
    .await;

    let failed = void_batch_sale(
        State(db.clone()),
        Path(1),
        Extension("1".to_string()),
        Extension(UserRole::Admin),
        void_payload("forced rollback"),
    )
    .await;
    assert!(matches!(failed, Err(StatusCode::INTERNAL_SERVER_ERROR)));

    assert_eq!(
        query_i64(&db, "SELECT COUNT(*)::bigint AS v FROM batch_sale_voids").await,
        0
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM ledger_entries
             WHERE reference_table = 'batch_sale_voids'",
        )
        .await,
        0
    );
    assert_eq!(
        query_text(&db, "SELECT status::text AS v FROM orders WHERE order_id = 1").await,
        "CONFIRMED"
    );
    assert_eq!(
        query_i64(&db, "SELECT COUNT(*)::bigint AS v FROM audit_log").await,
        0
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT current_balance AS v FROM ledger_accounts WHERE account_id = 110",
        )
        .await,
        Decimal::from(500)
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT current_balance AS v FROM ledger_accounts WHERE account_id = 108",
        )
        .await,
        Decimal::from(500)
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT available_chicken_count AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        90
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT revenue AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        Decimal::from(500)
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM trader_ledger_entries
             WHERE type = 'payment' AND amount = 200",
        )
        .await,
        1
    );

    test.cleanup().await;
}

#[tokio::test]
async fn pre_cutover_unlinked_sale_fails_closed_when_order_link_drifted() {
    let Some(test) = setup().await else { return; };
    let db = test.db.clone();
    seed_base(&db).await;
    // Pre-04 supervisor sale: order_id NULL, app_trader_id NULL, origin NULL.
    exec(
        &db,
        "INSERT INTO orders (
            order_id, inquiry_number, trader_id, batch_id, timeslot_id,
            requested_weight, status, actual_weight, actual_birds, entry_rate,
            total_amount, created_at, confirmed_at
         ) VALUES (
            1, 'INQ-LEGACY', 1, 1, 1,
            50, 'CONFIRMED', 50, 10, 10,
            500, now() - interval '3 days', now() - interval '2 days'
         )",
    )
    .await;
    exec(
        &db,
        "INSERT INTO batch_sales (
            id, item_code, batch_id, trader_id, app_trader_id,
            avg_weight, rate, quantity, value, payment_type, sale_date, created_at, order_id, sale_origin
         ) VALUES (
            1, 'DC101', 1, 10, NULL,
            5, 10, 10, 500, 'RECEIVABLE', (now() - interval '2 days')::date, now() - interval '2 days', NULL, NULL
         )",
    )
    .await;
    exec(
        &db,
        "INSERT INTO batch_closure_summary (
            batch_id, start_date, end_date, initial_chicken_count,
            available_chicken_count, revenue, gross_profit
         ) VALUES (1, CURRENT_DATE - 30, CURRENT_DATE, 100, 90, 500, 500)",
    )
    .await;
    exec(
        &db,
        "INSERT INTO ledger_entries (
            account_id, debit, credit, txn_date, reference_table, reference_id,
            narration, txn_group_id, created_at, created_by
         ) VALUES
            (110, 500, NULL, CURRENT_DATE, 'batch_sales', 1, 'Sale', '00000000-0000-0000-0000-000000000001', now(), 1),
            (108, NULL, 500, CURRENT_DATE, 'batch_sales', 1, 'Revenue', '00000000-0000-0000-0000-000000000001', now(), 1)",
    )
    .await;
    exec(
        &db,
        "UPDATE ledger_accounts SET current_balance = 500 WHERE account_id IN (108, 110)",
    )
    .await;
    // App trader has since been relinked/unlinked, so matching by current
    // linked_trader_id would miss the old order candidate.
    exec(&db, "UPDATE app_traders SET linked_trader_id = 999 WHERE id = 1").await;

    let result = void_batch_sale(
        State(db.clone()),
        Path(1),
        Extension("1".to_string()),
        Extension(UserRole::Admin),
        void_payload("legacy link drift"),
    )
    .await;
    assert!(matches!(result, Err(StatusCode::CONFLICT)));
    assert_eq!(
        query_i64(&db, "SELECT COUNT(*)::bigint AS v FROM batch_sale_voids").await,
        0
    );
    assert_eq!(
        query_text(&db, "SELECT status::text AS v FROM orders WHERE order_id = 1").await,
        "CONFIRMED"
    );
    assert_eq!(
        query_decimal(
            &db,
            "SELECT current_balance AS v FROM ledger_accounts WHERE account_id = 110",
        )
        .await,
        Decimal::from(500)
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM ledger_entries
             WHERE reference_table = 'batch_sale_voids'",
        )
        .await,
        0
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT available_chicken_count AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        90
    );
    test.cleanup().await;
}

#[tokio::test]
async fn pre_cutover_direct_app_sale_with_unlinked_debit_candidate_fails_closed() {
    let Some(test) = setup().await else { return; };
    let db = test.db.clone();
    seed_base(&db).await;
    exec(
        &db,
        "INSERT INTO batch_sales (
            id, item_code, batch_id, trader_id, app_trader_id,
            avg_weight, rate, quantity, value, payment_type, sale_date, created_at, order_id, sale_origin
         ) VALUES (
            1, 'DC101', 1, 10, 1,
            10, 50, 4, 500, 'RECEIVABLE', CURRENT_DATE, now(), NULL, NULL
         )",
    )
    .await;
    // Pre-05 manual app debit lacks batch_sale_id; it is a candidate only,
    // never fuzzy-linked or mutated by the void.
    exec(
        &db,
        "INSERT INTO trader_ledger_entries (trader_id, type, amount, payment_mode)
         VALUES (1, 'debit', 500, NULL)",
    )
    .await;
    exec(
        &db,
        "INSERT INTO batch_closure_summary (
            batch_id, start_date, end_date, initial_chicken_count,
            available_chicken_count, revenue, gross_profit
         ) VALUES (1, CURRENT_DATE - 30, CURRENT_DATE, 100, 96, 500, 500)",
    )
    .await;
    exec(
        &db,
        "INSERT INTO ledger_entries (
            account_id, debit, credit, txn_date, reference_table, reference_id,
            narration, txn_group_id, created_at, created_by
         ) VALUES
            (110, 500, NULL, CURRENT_DATE, 'batch_sales', 1, 'Sale', '00000000-0000-0000-0000-000000000002', now(), 1),
            (108, NULL, 500, CURRENT_DATE, 'batch_sales', 1, 'Revenue', '00000000-0000-0000-0000-000000000002', now(), 1)",
    )
    .await;

    let result = void_batch_sale(
        State(db.clone()),
        Path(1),
        Extension("1".to_string()),
        Extension(UserRole::Admin),
        void_payload("legacy unlinked debit"),
    )
    .await;
    assert!(matches!(result, Err(StatusCode::CONFLICT)));
    assert_eq!(
        query_i64(&db, "SELECT COUNT(*)::bigint AS v FROM batch_sale_voids").await,
        0
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM trader_ledger_entries
             WHERE type = 'debit' AND batch_sale_id IS NULL AND amount = 500",
        )
        .await,
        1
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT COUNT(*)::bigint AS v FROM trader_ledger_entries WHERE type = 'reversal'",
        )
        .await,
        0
    );
    assert_eq!(
        query_i64(
            &db,
            "SELECT available_chicken_count AS v FROM batch_closure_summary WHERE batch_id = 1",
        )
        .await,
        96
    );
    test.cleanup().await;
}
