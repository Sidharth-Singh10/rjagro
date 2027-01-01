//! Database-backed idempotency for trader payment writes.
//!
//! The client generates a UUID `idempotency_key` per payment intent. The
//! server claims `(actor_id, endpoint, idempotency_key)` by inserting a row in
//! `payment_idempotency_keys` inside the same transaction that creates the
//! payment and all of its ledger effects. PostgreSQL's unique constraint makes
//! concurrent retries wait for the first transaction, then replay the original
//! payment response by result id instead of writing a second payment. The claim
//! and result id commit atomically, so a crash rolls everything back and a retry
//! runs once; after commit, a retry (even after a server restart) loads the
//! original payment row and returns the same response.
//!
//! Only a SHA-256 fingerprint of the semantic request fields is stored, never
//! raw notes/reference/screenshot request payloads. The original response is
//! reconstructed from the immutable payment/ledger row referenced by
//! `result_id`, so notes/reference/screenshot are not duplicated in this table.

use crate::consts::round_money;
use crate::models::CreateTraderPayment;
use axum::http::StatusCode;
use chrono::Utc;
use entity::payment_idempotency_keys;
use sea_orm::prelude::Decimal;
use sea_orm::ActiveModelTrait;
use sea_orm::ActiveValue::Set;
use sea_orm::ColumnTrait;
use sea_orm::DatabaseConnection;
use sea_orm::DatabaseTransaction;
use sea_orm::EntityTrait;
use sea_orm::QueryFilter;
use sea_orm::TransactionTrait;
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub const ENDPOINT_LEDGER_PAYMENT: &str = "POST /ledger/traders/{id}/payments";
pub const ENDPOINT_LEGACY_TRADER_PAYMENT: &str = "POST /insert/trader_payment";
const RESPONSE_OK: i32 = 200;

#[derive(Clone, Debug)]
pub struct PaymentClaim {
    pub actor_id: i32,
    pub endpoint: &'static str,
    pub idempotency_key: Uuid,
    pub trader_id: i32,
    pub request_hash: String,
}

pub enum ClaimOutcome {
    /// The claim row exists in this uncommitted transaction. The caller must
    /// execute the payment effects in `txn` and then call `complete_and_commit`
    /// or roll the transaction back.
    Claimed {
        txn: DatabaseTransaction,
        claim_id: Uuid,
    },
    /// Another transaction already committed this exact request. The caller
    /// must load its endpoint-specific result row and replay the response.
    Replay { result_id: i32 },
}

/// Parse the authenticated subject used as the idempotency scope.
pub(crate) fn parse_actor_id(sub: &str) -> Result<i32, StatusCode> {
    sub.parse::<i32>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or(StatusCode::UNAUTHORIZED)
}

/// A key is mandatory on both payment endpoints. Missing, empty, malformed or
/// nil UUIDs are rejected — there is no keyless compatibility path.
pub(crate) fn parse_idempotency_key(raw: Option<&str>) -> Result<Uuid, StatusCode> {
    let raw = raw.map(str::trim).filter(|value| !value.is_empty());
    let raw = raw.ok_or(StatusCode::BAD_REQUEST)?;
    let parsed = Uuid::parse_str(raw).map_err(|_| StatusCode::BAD_REQUEST)?;
    if parsed.is_nil() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(parsed)
}

fn normalized_amount(amount: Decimal) -> String {
    amount.normalize().to_string()
}

fn sha256_hex(serialized: &str) -> String {
    let digest = Sha256::digest(serialized.as_bytes());
    hex::encode(digest)
}

/// Fingerprint of the semantic payload for POST /ledger/traders/{id}/payments.
/// Trader, rounded amount, normalized mode and screenshot URL all participate.
pub(crate) fn ledger_payment_fingerprint(
    trader_id: i32,
    amount: Decimal,
    payment_mode: &str,
    screenshot_url: Option<&str>,
) -> String {
    #[derive(Serialize)]
    struct Canonical<'a> {
        endpoint: &'static str,
        trader_id: i32,
        amount: String,
        payment_mode: &'a str,
        screenshot_url: Option<&'a str>,
    }

    let canonical = Canonical {
        endpoint: ENDPOINT_LEDGER_PAYMENT,
        trader_id,
        amount: normalized_amount(round_money(amount)),
        payment_mode,
        screenshot_url,
    };
    sha256_hex(&serde_json::to_string(&canonical).expect("serialize canonical payment"))
}

/// Fingerprint of the semantic payload for POST /insert/trader_payment.
/// `created_by` is deliberately excluded because the authenticated actor
/// replaces the client-supplied value; `idempotency_key` is the lookup key,
/// not payload. Trader, amount, date, mode, reference and notes all conflict
/// when changed under the same key.
pub(crate) fn legacy_payment_fingerprint(payload: &CreateTraderPayment) -> String {
    #[derive(Serialize)]
    struct Canonical<'a> {
        endpoint: &'static str,
        trader_id: i32,
        amount: String,
        payment_date: String,
        payment_mode: Option<&'a str>,
        reference_number: Option<&'a str>,
        notes: Option<&'a str>,
    }

    let canonical = Canonical {
        endpoint: ENDPOINT_LEGACY_TRADER_PAYMENT,
        trader_id: payload.trader_id,
        amount: normalized_amount(payload.amount),
        payment_date: payload.payment_date.to_string(),
        payment_mode: payload.payment_mode.as_deref(),
        reference_number: payload.reference_number.as_deref(),
        notes: payload.notes.as_deref(),
    };
    sha256_hex(&serde_json::to_string(&canonical).expect("serialize canonical payment"))
}

fn resolve_existing_claim(
    existing: payment_idempotency_keys::Model,
    claim: &PaymentClaim,
) -> Result<i32, StatusCode> {
    if existing.trader_id != claim.trader_id || existing.request_hash != claim.request_hash {
        return Err(StatusCode::CONFLICT);
    }
    if existing.response_status != RESPONSE_OK || existing.completed_at.is_none() {
        tracing::error!(
            claim_id = %existing.id,
            "committed payment idempotency claim is missing its completion marker"
        );
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    match existing.result_id {
        Some(result_id) if result_id > 0 => Ok(result_id),
        _ => {
            tracing::error!(
                claim_id = %existing.id,
                "committed payment idempotency claim is missing its result id"
            );
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

/// Claim the idempotency key or replay/conflict against a committed claim.
pub(crate) async fn claim_payment(
    db: &DatabaseConnection,
    claim: &PaymentClaim,
) -> Result<ClaimOutcome, StatusCode> {
    let txn = db.begin().await.map_err(|e| {
        tracing::error!(error = ?e, "failed to begin payment transaction");
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let claim_id = Uuid::new_v4();
    let row = payment_idempotency_keys::ActiveModel {
        id: Set(claim_id),
        actor_id: Set(claim.actor_id),
        endpoint: Set(claim.endpoint.to_string()),
        idempotency_key: Set(claim.idempotency_key),
        trader_id: Set(claim.trader_id),
        request_hash: Set(claim.request_hash.clone()),
        response_status: Set(0),
        result_id: Set(None),
        created_at: Set(Utc::now().into()),
        completed_at: Set(None),
    };

    match row.insert(&txn).await {
        Ok(_) => Ok(ClaimOutcome::Claimed { txn, claim_id }),
        Err(insert_error) => {
            // A unique-key retry blocks here until the first transaction commits
            // or rolls back. Roll back our transaction (and clear its aborted
            // state) before reading the committed row.
            if let Err(rollback_error) = txn.rollback().await {
                tracing::error!(error = ?rollback_error, "failed to roll back conflicting claim transaction");
            }

            let existing = payment_idempotency_keys::Entity::find()
                .filter(payment_idempotency_keys::Column::ActorId.eq(claim.actor_id))
                .filter(payment_idempotency_keys::Column::Endpoint.eq(claim.endpoint))
                .filter(payment_idempotency_keys::Column::IdempotencyKey.eq(claim.idempotency_key))
                .one(db)
                .await
                .map_err(|e| {
                    tracing::error!(error = ?e, "failed to read existing payment idempotency claim");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;

            match existing {
                Some(existing) => {
                    tracing::debug!(
                        actor_id = claim.actor_id,
                        endpoint = claim.endpoint,
                        "replaying or rejecting existing payment idempotency claim"
                    );
                    resolve_existing_claim(existing, claim)
                        .map(|result_id| ClaimOutcome::Replay { result_id })
                }
                None => {
                    tracing::error!(
                        error = ?insert_error,
                        actor_id = claim.actor_id,
                        endpoint = claim.endpoint,
                        "failed to claim payment idempotency key"
                    );
                    Err(StatusCode::INTERNAL_SERVER_ERROR)
                }
            }
        }
    }
}

/// Store the result id on the claimed row and commit claim + payment effects
/// atomically. The response body is reconstructed from the payment row.
pub(crate) async fn complete_and_commit(
    txn: DatabaseTransaction,
    claim_id: Uuid,
    result_id: i32,
) -> Result<(), StatusCode> {
    let current = match payment_idempotency_keys::Entity::find_by_id(claim_id)
        .one(&txn)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            tracing::error!(claim_id = %claim_id, "claimed payment idempotency row disappeared");
            let _ = txn.rollback().await;
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        Err(e) => {
            tracing::error!(error = ?e, "failed to reload payment idempotency claim");
            let _ = txn.rollback().await;
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    let mut active: payment_idempotency_keys::ActiveModel = current.into();
    active.response_status = Set(RESPONSE_OK);
    active.result_id = Set(Some(result_id));
    active.completed_at = Set(Some(Utc::now().into()));

    if let Err(e) = active.update(&txn).await {
        tracing::error!(error = ?e, "failed to store payment idempotency result");
        let _ = txn.rollback().await;
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }

    if let Err(e) = txn.commit().await {
        tracing::error!(error = ?e, "failed to commit payment transaction");
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }

    Ok(())
}

pub(crate) async fn rollback(txn: DatabaseTransaction) {
    if let Err(e) = txn.rollback().await {
        tracing::error!(error = ?e, "failed to roll back payment transaction");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::trader_ledger::{authorize_payment_write, create_trader_payment_handler};
    use crate::handlers::traders::create_trader_payment;
    use crate::models::CreateTraderPaymentPayload;
    use axum::extract::{Path, State};
    use axum::{Extension, Json};
    use chrono::NaiveDate;
    use entity::sea_orm_active_enums::UserRole;
    use sea_orm::{ConnectOptions, Database};
    use std::time::Duration;

    fn valid_key() -> &'static str {
        "3f4c3f7e-9d2a-4c5b-8a11-7b2f9d0e1a2b"
    }

    fn legacy_payload(amount: Decimal) -> CreateTraderPayment {
        CreateTraderPayment {
            trader_id: 7,
            amount,
            payment_date: NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(),
            payment_mode: Some("Bank Transfer".into()),
            reference_number: Some("TXN-1".into()),
            notes: Some("first note".into()),
            created_by: 999,
            idempotency_key: Some(valid_key().into()),
        }
    }

    fn ledger_payload(amount: Decimal, key: Option<&str>) -> CreateTraderPaymentPayload {
        CreateTraderPaymentPayload {
            amount,
            payment_mode: "cash".into(),
            screenshot_url: None,
            idempotency_key: key.map(str::to_string),
        }
    }

    async fn unreachable_lazy_db() -> DatabaseConnection {
        let mut opt = ConnectOptions::new("postgres://test:test@127.0.0.1:1/test");
        opt.connect_lazy(true)
            .max_connections(1)
            .connect_timeout(Duration::from_millis(50))
            .acquire_timeout(Duration::from_millis(50));
        Database::connect(opt).await.expect("lazy connection")
    }

    #[test]
    fn idempotency_key_must_be_a_non_nil_uuid() {
        assert!(parse_idempotency_key(Some(valid_key())).is_ok());
        assert!(parse_idempotency_key(Some(" 3F4C3F7E-9D2A-4C5B-8A11-7B2F9D0E1A2B ")).is_ok());
        for bad in [
            None,
            Some(""),
            Some("   "),
            Some("not-a-uuid"),
            Some("00000000-0000-0000-0000-000000000000"),
        ] {
            assert_eq!(parse_idempotency_key(bad), Err(StatusCode::BAD_REQUEST));
        }
    }

    #[test]
    fn actor_must_be_a_positive_integer_subject() {
        assert_eq!(parse_actor_id("42"), Ok(42));
        assert_eq!(parse_actor_id("0"), Err(StatusCode::UNAUTHORIZED));
        assert_eq!(parse_actor_id("-1"), Err(StatusCode::UNAUTHORIZED));
        assert_eq!(
            parse_actor_id("admin@example.com"),
            Err(StatusCode::UNAUTHORIZED)
        );
    }

    #[test]
    fn ledger_fingerprint_is_stable_and_detects_every_semantic_change() {
        let amount_a: Decimal = "100".parse().unwrap();
        let amount_b: Decimal = "100.00".parse().unwrap();
        let base = ledger_payment_fingerprint(11, amount_a, "cash", Some("https://img/1"));
        assert_eq!(
            base,
            ledger_payment_fingerprint(11, amount_b, "cash", Some("https://img/1"))
        );
        assert_eq!(
            base,
            ledger_payment_fingerprint(
                11,
                "100.004".parse().unwrap(),
                "cash",
                Some("https://img/1")
            )
        );
        assert_ne!(
            base,
            ledger_payment_fingerprint(12, amount_a, "cash", Some("https://img/1"))
        );
        assert_ne!(
            base,
            ledger_payment_fingerprint(11, amount_a, "bank", Some("https://img/1"))
        );
        assert_ne!(
            base,
            ledger_payment_fingerprint(11, Decimal::from(101), "cash", Some("https://img/1"))
        );
        assert_ne!(base, ledger_payment_fingerprint(11, amount_a, "cash", None));
        assert_eq!(base.len(), 64);
    }

    #[test]
    fn legacy_fingerprint_detects_payload_conflicts_but_ignores_created_by_and_key() {
        let base = legacy_payment_fingerprint(&legacy_payload(Decimal::from(250)));
        let mut same = legacy_payload(Decimal::new(25000, 2));
        same.created_by = 1;
        same.idempotency_key = Some(Uuid::new_v4().to_string());
        assert_eq!(base, legacy_payment_fingerprint(&same));

        let mut other_trader = legacy_payload(Decimal::from(250));
        other_trader.trader_id = 8;
        assert_ne!(base, legacy_payment_fingerprint(&other_trader));

        let other_amount = legacy_payload(Decimal::from(251));
        assert_ne!(base, legacy_payment_fingerprint(&other_amount));

        let mut other_date = legacy_payload(Decimal::from(250));
        other_date.payment_date = NaiveDate::from_ymd_opt(2027, 1, 2).unwrap();
        assert_ne!(base, legacy_payment_fingerprint(&other_date));

        let mut other_mode = legacy_payload(Decimal::from(250));
        other_mode.payment_mode = Some("Cash".into());
        assert_ne!(base, legacy_payment_fingerprint(&other_mode));

        let mut other_reference = legacy_payload(Decimal::from(250));
        other_reference.reference_number = Some("TXN-2".into());
        assert_ne!(base, legacy_payment_fingerprint(&other_reference));

        let mut other_notes = legacy_payload(Decimal::from(250));
        other_notes.notes = Some("other".into());
        assert_ne!(base, legacy_payment_fingerprint(&other_notes));
    }

    #[test]
    fn existing_claim_replays_only_matching_payload_and_never_leaks() {
        let key = Uuid::parse_str(valid_key()).unwrap();
        let claim = PaymentClaim {
            actor_id: 1,
            endpoint: ENDPOINT_LEDGER_PAYMENT,
            idempotency_key: key,
            trader_id: 11,
            request_hash: "hash-a".into(),
        };
        let mut row = payment_idempotency_keys::Model {
            id: Uuid::new_v4(),
            actor_id: 1,
            endpoint: ENDPOINT_LEDGER_PAYMENT.into(),
            idempotency_key: key,
            trader_id: 11,
            request_hash: "hash-a".into(),
            response_status: 200,
            result_id: Some(5),
            created_at: Utc::now().into(),
            completed_at: Some(Utc::now().into()),
        };
        assert_eq!(resolve_existing_claim(row.clone(), &claim), Ok(5));

        row.request_hash = "hash-b".into();
        assert_eq!(
            resolve_existing_claim(row.clone(), &claim),
            Err(StatusCode::CONFLICT)
        );
        row.request_hash = "hash-a".into();
        row.trader_id = 12;
        assert_eq!(
            resolve_existing_claim(row.clone(), &claim),
            Err(StatusCode::CONFLICT)
        );

        row.trader_id = 11;
        row.response_status = 0;
        assert_eq!(
            resolve_existing_claim(row.clone(), &claim),
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        );
        row.response_status = 200;
        row.result_id = None;
        assert_eq!(
            resolve_existing_claim(row, &claim),
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        );
    }

    #[tokio::test]
    async fn keyless_and_invalid_key_requests_are_rejected_before_database_access() {
        let db = unreachable_lazy_db().await;
        for key in [None, Some(""), Some("not-a-uuid")] {
            let result = create_trader_payment_handler(
                State(db.clone()),
                Path(11),
                Extension("1".to_string()),
                Extension(UserRole::Admin),
                Json(ledger_payload(Decimal::from(100), key)),
            )
            .await;
            assert_eq!(result.map(|_| ()), Err(StatusCode::BAD_REQUEST));
        }
    }

    #[tokio::test]
    async fn trader_is_denied_before_key_validation_or_database_access() {
        assert_eq!(
            authorize_payment_write(&UserRole::Trader),
            Err(StatusCode::FORBIDDEN)
        );
        let db = unreachable_lazy_db().await;
        let result = create_trader_payment_handler(
            State(db),
            Path(11),
            Extension("11".to_string()),
            Extension(UserRole::Trader),
            Json(ledger_payload(Decimal::from(100), Some(valid_key()))),
        )
        .await;
        assert_eq!(result.map(|_| ()), Err(StatusCode::FORBIDDEN));
    }

    #[tokio::test]
    async fn legacy_payment_rejects_keyless_invalid_actor_and_nonpositive_requests_before_database_access(
    ) {
        let db = unreachable_lazy_db().await;
        for key in [None, Some(""), Some("bad")] {
            let mut payload = legacy_payload(Decimal::from(100));
            payload.idempotency_key = key.map(str::to_string);
            let result =
                create_trader_payment(State(db.clone()), Extension("1".to_string()), Json(payload))
                    .await;
            assert_eq!(result.map(|_| ()), Err(StatusCode::BAD_REQUEST));
        }

        let bad_actor = create_trader_payment(
            State(db.clone()),
            Extension("not-a-user-id".to_string()),
            Json(legacy_payload(Decimal::from(100))),
        )
        .await;
        assert_eq!(bad_actor.map(|_| ()), Err(StatusCode::UNAUTHORIZED));

        for amount in ["0", "-1"] {
            let result = create_trader_payment(
                State(db.clone()),
                Extension("1".to_string()),
                Json(legacy_payload(amount.parse().unwrap())),
            )
            .await;
            assert_eq!(result.map(|_| ()), Err(StatusCode::BAD_REQUEST));
        }
    }

    #[tokio::test]
    async fn valid_key_staff_payment_reaches_database() {
        let db = unreachable_lazy_db().await;
        let result = create_trader_payment_handler(
            State(db),
            Path(11),
            Extension("1".to_string()),
            Extension(UserRole::Admin),
            Json(ledger_payload(Decimal::from(100), Some(valid_key()))),
        )
        .await;
        assert_eq!(result.map(|_| ()), Err(StatusCode::INTERNAL_SERVER_ERROR));
    }
}

#[cfg(test)]
mod db_tests {
    use super::*;
    use crate::handlers::trader_ledger::create_trader_payment_handler;
    use crate::handlers::traders::create_trader_payment;
    use crate::models::CreateTraderPaymentPayload;
    use axum::extract::{Path, State};
    use axum::{Extension, Json};
    use chrono::NaiveDate;
    use entity::sea_orm_active_enums::UserRole;
    use sea_orm::{ConnectOptions, ConnectionTrait, Database, DatabaseConnection};
    use std::time::Duration;
    use uuid::Uuid;

    const SETUP_DDL: &[&str] = &[
        "CREATE TYPE ledger_entry_type AS ENUM ('debit', 'payment')",
        "CREATE TYPE payment_mode AS ENUM ('cash', 'bank')",
        "CREATE TYPE user_role AS ENUM ('admin', 'supervisor', 'accountant', 'trader')",
        "CREATE TYPE ledger_account_type AS ENUM ('asset', 'liability', 'equity', 'revenue', 'expense')",
        "CREATE TABLE users (user_id serial PRIMARY KEY, name varchar(100) NOT NULL, email varchar(100) NOT NULL UNIQUE, password varchar(100) NOT NULL, role user_role NOT NULL, created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP, phone varchar(15))",
        "CREATE TABLE traders (trader_id serial PRIMARY KEY, name varchar(100) NOT NULL, phone_number varchar(15) NOT NULL, address text NOT NULL, bank_account_no varchar(30) NOT NULL, bank_name varchar(100) NOT NULL, ifsc_code varchar(15) NOT NULL, created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP)",
        "CREATE TABLE app_traders (id serial PRIMARY KEY, email varchar(255) NOT NULL UNIQUE, name varchar(150) NOT NULL, phone varchar(15) NOT NULL UNIQUE, credit_limit numeric(18,2), credit_terms_days integer, created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP, password_hash varchar(255) NOT NULL, linked_trader_id integer REFERENCES traders(trader_id))",
        "CREATE TABLE orders(trader_id int,status text,total_amount numeric)",
        "CREATE TABLE ledger_accounts (account_id integer PRIMARY KEY, name varchar(150) NOT NULL, account_type ledger_account_type NOT NULL, current_balance numeric(18,2) NOT NULL DEFAULT 0.00, created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP)",
        "CREATE TABLE ledger_entries (entry_id serial PRIMARY KEY, account_id integer NOT NULL REFERENCES ledger_accounts(account_id), debit numeric(18,2), credit numeric(18,2), txn_date date NOT NULL, reference_table varchar(100), reference_id integer, narration text, txn_group_id uuid NOT NULL, created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP, created_by integer NOT NULL REFERENCES users(user_id))",
        "CREATE TABLE trader_payments (payment_id serial PRIMARY KEY, trader_id integer NOT NULL REFERENCES traders(trader_id), amount numeric(18,2) NOT NULL, payment_date date NOT NULL, payment_mode varchar(50), reference_number varchar(100), notes text, created_at timestamptz NOT NULL DEFAULT now(), created_by integer REFERENCES users(user_id), txn_group_id uuid)",
        "CREATE TABLE trader_ledger_entries (id serial PRIMARY KEY, trader_id integer NOT NULL REFERENCES app_traders(id), order_id integer, batch_sale_id integer, type ledger_entry_type NOT NULL, amount numeric(18,2) NOT NULL, payment_mode payment_mode, screenshot_url text, created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP)",
        "CREATE TABLE payment_idempotency_keys (id uuid PRIMARY KEY, actor_id integer NOT NULL, endpoint varchar(100) NOT NULL, idempotency_key uuid NOT NULL, trader_id integer NOT NULL, request_hash char(64) NOT NULL, response_status integer NOT NULL DEFAULT 0, result_id integer, created_at timestamptz NOT NULL DEFAULT CURRENT_TIMESTAMP, completed_at timestamptz, CONSTRAINT payment_idempotency_actor_endpoint_key_key UNIQUE (actor_id, endpoint, idempotency_key), CONSTRAINT payment_idempotency_key_not_nil CHECK (idempotency_key <> '00000000-0000-0000-0000-000000000000'::uuid), CONSTRAINT payment_idempotency_response_hash_len CHECK (char_length(request_hash) = 64), CONSTRAINT payment_idempotency_result_positive CHECK (result_id IS NULL OR result_id > 0))",
        "CREATE INDEX idx_payment_idempotency_actor_trader_created ON payment_idempotency_keys (actor_id, trader_id, created_at)",
        "INSERT INTO users (user_id, name, email, password, role) VALUES (1, 'Admin One', 'admin1@test.local', 'x', 'admin'), (2, 'Admin Two', 'admin2@test.local', 'x', 'admin'), (3, 'Trader User', 'trader@test.local', 'x', 'trader')",
        "INSERT INTO traders (trader_id, name, phone_number, address, bank_account_no, bank_name, ifsc_code) VALUES (1, 'Legacy One', '1000000001', 'addr', 'acct1', 'bank', 'IFSC1'), (2, 'Legacy Two', '1000000002', 'addr', 'acct2', 'bank', 'IFSC2')",
        "INSERT INTO app_traders (id, email, name, phone, password_hash, linked_trader_id) VALUES (10, 'app10@test.local', 'App Ten', '2000000010', 'hash', 1), (11, 'app11@test.local', 'App Eleven', '2000000011', 'hash', 1)",
        "INSERT INTO ledger_accounts (account_id, name, account_type, current_balance) VALUES (101, 'Cash', 'asset', 0), (110, 'Receivable', 'asset', 0), (113,'Customer Advances','liability',0)",
    ];

    struct TestDb {
        db: DatabaseConnection,
        admin: DatabaseConnection,
        schema: String,
        url: String,
    }

    impl TestDb {
        async fn connect_schema(url: &str, schema: &str) -> DatabaseConnection {
            let mut opt = ConnectOptions::new(url);
            opt.set_schema_search_path(schema.to_string())
                .max_connections(20)
                .min_connections(1)
                .connect_timeout(Duration::from_secs(10))
                .acquire_timeout(Duration::from_secs(10));
            Database::connect(opt).await.expect("connect test schema")
        }

        async fn new() -> Option<Self> {
            let Ok(url) = std::env::var("PAYMENT_IDEMPOTENCY_TEST_DATABASE_URL") else {
                eprintln!(
                    "skipping DB-backed payment idempotency test: set PAYMENT_IDEMPOTENCY_TEST_DATABASE_URL to a disposable test database"
                );
                return None;
            };
            let db_name = url
                .rsplit('/')
                .next()
                .unwrap_or("")
                .split('?')
                .next()
                .unwrap_or("");
            assert!(
                db_name.to_ascii_lowercase().contains("test"),
                "refusing to run idempotency tests against non-test database name: {db_name}"
            );

            let admin = Database::connect(&url).await.expect("connect test admin");
            let schema = format!("payment_idem_test_{}", Uuid::new_v4().simple());
            admin
                .execute_unprepared(&format!("CREATE SCHEMA {schema}"))
                .await
                .expect("create test schema");
            let db = Self::connect_schema(&url, &schema).await;
            for ddl in SETUP_DDL {
                db.execute_unprepared(ddl)
                    .await
                    .unwrap_or_else(|e| panic!("setup ddl failed: {ddl}: {e:?}"));
            }
            Some(Self {
                db,
                admin,
                schema,
                url,
            })
        }

        async fn cleanup(self) {
            let _ = self.db.close().await;
            let _ = self
                .admin
                .execute_unprepared(&format!("DROP SCHEMA {} CASCADE", self.schema))
                .await;
            let _ = self.admin.close().await;
        }

        async fn reconnect(&self) -> DatabaseConnection {
            Self::connect_schema(&self.url, &self.schema).await
        }
    }

    fn key() -> String {
        Uuid::new_v4().to_string()
    }

    fn ledger_payload(
        amount: &str,
        mode: &str,
        key: &str,
        screenshot: Option<&str>,
    ) -> CreateTraderPaymentPayload {
        CreateTraderPaymentPayload {
            amount: amount.parse().unwrap(),
            payment_mode: mode.to_string(),
            screenshot_url: screenshot.map(str::to_string),
            idempotency_key: Some(key.to_string()),
        }
    }

    fn legacy_payload(
        trader_id: i32,
        amount: &str,
        reference: &str,
        key: &str,
    ) -> CreateTraderPayment {
        CreateTraderPayment {
            trader_id,
            amount: amount.parse().unwrap(),
            payment_date: NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(),
            payment_mode: Some("Bank Transfer".into()),
            reference_number: Some(reference.into()),
            notes: Some("sensitive note".into()),
            created_by: 999,
            idempotency_key: Some(key.to_string()),
        }
    }

    async fn call_ledger(
        db: &DatabaseConnection,
        actor: &str,
        role: UserRole,
        trader_id: i32,
        payload: CreateTraderPaymentPayload,
    ) -> Result<serde_json::Value, StatusCode> {
        create_trader_payment_handler(
            State(db.clone()),
            Path(trader_id),
            Extension(actor.to_string()),
            Extension(role),
            Json(payload),
        )
        .await
        .map(|Json(value)| serde_json::to_value(value).expect("serialize ledger response"))
    }

    async fn call_legacy(
        db: &DatabaseConnection,
        actor: &str,
        payload: CreateTraderPayment,
    ) -> Result<serde_json::Value, StatusCode> {
        create_trader_payment(
            State(db.clone()),
            Extension(actor.to_string()),
            Json(payload),
        )
        .await
        .map(|Json(value)| serde_json::to_value(value).expect("serialize legacy response"))
    }

    async fn count(db: &DatabaseConnection, table: &str) -> i64 {
        use sea_orm::{DbBackend, Statement};
        let row = db
            .query_one(Statement::from_string(
                DbBackend::Postgres,
                format!("SELECT COUNT(*)::bigint AS n FROM {table}"),
            ))
            .await
            .unwrap()
            .unwrap();
        row.try_get::<i64>("", "n").unwrap()
    }

    #[tokio::test]
    async fn concurrent_retry_waits_then_replays_original_response_with_one_write() {
        let Some(test) = TestDb::new().await else {
            return;
        };
        let k = key();
        let payload = ledger_payload("100", "cash", &k, Some("https://img/one"));
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let db = test.db.clone();
            let barrier = barrier.clone();
            let payload = CreateTraderPaymentPayload {
                amount: payload.amount,
                payment_mode: payload.payment_mode.clone(),
                screenshot_url: payload.screenshot_url.clone(),
                idempotency_key: payload.idempotency_key.clone(),
            };
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                call_ledger(&db, "1", UserRole::Admin, 10, payload).await
            }));
        }
        let mut responses = Vec::new();
        for handle in handles {
            responses.push(handle.await.unwrap().expect("all retries succeed"));
        }
        let first = responses[0].clone();
        for response in &responses {
            assert_eq!(
                response, &first,
                "every concurrent retry replays the same response"
            );
        }
        assert_eq!(count(&test.db, "trader_ledger_entries").await, 1);
        assert_eq!(count(&test.db, "trader_payments").await, 1);
        assert_eq!(count(&test.db, "ledger_entries").await, 2);
        assert_eq!(count(&test.db, "payment_idempotency_keys").await, 1);
        test.cleanup().await;
    }

    #[tokio::test]
    async fn in_flight_claim_blocks_concurrent_claim_until_commit_then_replays() {
        let Some(test) = TestDb::new().await else {
            return;
        };
        let k: Uuid = key().parse().unwrap();
        let claim = PaymentClaim {
            actor_id: 1,
            endpoint: ENDPOINT_LEDGER_PAYMENT,
            idempotency_key: k,
            trader_id: 10,
            request_hash: "a".repeat(64),
        };

        let ClaimOutcome::Claimed { txn, claim_id } = claim_payment(&test.db, &claim)
            .await
            .expect("first claim wins")
        else {
            panic!("first claim must be new");
        };

        let db2 = test.db.clone();
        let claim2 = claim.clone();
        let waiter = tokio::spawn(async move { claim_payment(&db2, &claim2).await });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !waiter.is_finished(),
            "second claim must wait on the uncommitted unique row"
        );

        let _ = complete_and_commit(txn, claim_id, 4242)
            .await
            .expect("first claim commits");
        let outcome = waiter.await.unwrap().expect("second claim resolves");
        match outcome {
            ClaimOutcome::Replay { result_id } => assert_eq!(result_id, 4242),
            ClaimOutcome::Claimed { .. } => panic!("second claim must replay, not write"),
        }
        assert_eq!(count(&test.db, "payment_idempotency_keys").await, 1);
        test.cleanup().await;
    }

    #[tokio::test]
    async fn rollback_of_claim_and_effects_allows_a_clean_retry() {
        let Some(test) = TestDb::new().await else {
            return;
        };
        let k = key();
        let claim = PaymentClaim {
            actor_id: 1,
            endpoint: ENDPOINT_LEDGER_PAYMENT,
            idempotency_key: k.parse().unwrap(),
            trader_id: 10,
            request_hash: ledger_payment_fingerprint(10, "100".parse().unwrap(), "cash", None),
        };
        let ClaimOutcome::Claimed { txn, .. } = claim_payment(&test.db, &claim).await.unwrap()
        else {
            panic!()
        };
        rollback(txn).await;
        assert_eq!(count(&test.db, "payment_idempotency_keys").await, 0);

        let response = call_ledger(
            &test.db,
            "1",
            UserRole::Admin,
            10,
            ledger_payload("100", "cash", &k, None),
        )
        .await
        .expect("retry succeeds after rolled-back claim");
        assert_eq!(response["amount"], "100.00");
        assert_eq!(count(&test.db, "trader_ledger_entries").await, 1);
        test.cleanup().await;
    }

    #[tokio::test]
    async fn conflicting_payload_under_same_key_returns_409_with_zero_extra_writes() {
        let Some(test) = TestDb::new().await else {
            return;
        };
        let k = key();
        let response = call_ledger(
            &test.db,
            "1",
            UserRole::Admin,
            10,
            ledger_payload("100", "cash", &k, Some("https://img/a")),
        )
        .await
        .unwrap();
        assert_eq!(response["amount"], "100.00");

        let conflicts = [
            call_ledger(
                &test.db,
                "1",
                UserRole::Admin,
                10,
                ledger_payload("101", "cash", &k, Some("https://img/a")),
            )
            .await,
            call_ledger(
                &test.db,
                "1",
                UserRole::Admin,
                10,
                ledger_payload("100", "bank", &k, Some("https://img/a")),
            )
            .await,
            call_ledger(
                &test.db,
                "1",
                UserRole::Admin,
                11,
                ledger_payload("100", "cash", &k, Some("https://img/a")),
            )
            .await,
            call_ledger(
                &test.db,
                "1",
                UserRole::Admin,
                10,
                ledger_payload("100", "cash", &k, Some("https://img/b")),
            )
            .await,
        ];
        for conflict in conflicts {
            assert_eq!(conflict.map(|_| ()), Err(StatusCode::CONFLICT));
        }
        assert_eq!(count(&test.db, "trader_ledger_entries").await, 1);
        assert_eq!(count(&test.db, "trader_payments").await, 1);
        assert_eq!(count(&test.db, "ledger_entries").await, 2);
        assert_eq!(count(&test.db, "payment_idempotency_keys").await, 1);

        // Same UUID on the other endpoint is a separate scope and still works.
        let legacy = call_legacy(&test.db, "1", legacy_payload(1, "250", "TXN-1", &k))
            .await
            .expect("endpoint scopes are independent");
        assert_eq!(legacy["amount"], "250.00");
        assert_eq!(count(&test.db, "trader_payments").await, 2);
        assert_eq!(count(&test.db, "ledger_entries").await, 4);
        assert_eq!(count(&test.db, "payment_idempotency_keys").await, 2);

        // Legacy conflicts on amount/mode/reference/notes/trader.
        let mut mode_changed = legacy_payload(1, "250", "TXN-1", &k);
        mode_changed.payment_mode = Some("Cash".into());
        let mut ref_changed = legacy_payload(1, "250", "TXN-2", &k);
        ref_changed.payment_mode = Some("Bank Transfer".into());
        let mut notes_changed = legacy_payload(1, "250", "TXN-1", &k);
        notes_changed.notes = Some("changed note".into());
        notes_changed.payment_mode = Some("Bank Transfer".into());
        for payload in [
            legacy_payload(1, "251", "TXN-1", &k),
            mode_changed,
            ref_changed,
            notes_changed,
            legacy_payload(2, "250", "TXN-1", &k),
        ] {
            assert_eq!(
                call_legacy(&test.db, "1", payload).await.map(|_| ()),
                Err(StatusCode::CONFLICT)
            );
        }
        assert_eq!(count(&test.db, "trader_payments").await, 2);
        assert_eq!(count(&test.db, "ledger_entries").await, 4);
        assert_eq!(count(&test.db, "payment_idempotency_keys").await, 2);

        test.cleanup().await;
    }

    #[tokio::test]
    async fn actor_scoping_isolates_keys_and_never_leaks_a_response() {
        let Some(test) = TestDb::new().await else {
            return;
        };
        let k = key();
        let first = call_ledger(
            &test.db,
            "1",
            UserRole::Admin,
            10,
            ledger_payload("100", "cash", &k, None),
        )
        .await
        .unwrap();
        let second = call_ledger(
            &test.db,
            "2",
            UserRole::Admin,
            10,
            ledger_payload("100", "cash", &k, None),
        )
        .await
        .expect("same key from another actor is a new payment");
        assert_ne!(first["id"], second["id"]);
        assert_eq!(count(&test.db, "trader_ledger_entries").await, 2);
        assert_eq!(count(&test.db, "payment_idempotency_keys").await, 2);

        assert_eq!(
            call_ledger(
                &test.db,
                "2",
                UserRole::Admin,
                10,
                ledger_payload("101", "cash", &k, None),
            )
            .await
            .map(|_| ()),
            Err(StatusCode::CONFLICT)
        );
        assert_eq!(count(&test.db, "trader_ledger_entries").await, 2);
        test.cleanup().await;
    }

    #[tokio::test]
    async fn replay_survives_reconnect_restart_and_new_key_allows_identical_payment() {
        let Some(test) = TestDb::new().await else {
            return;
        };
        let k = key();
        let original = call_ledger(
            &test.db,
            "1",
            UserRole::Admin,
            10,
            ledger_payload("75.50", "bank", &k, Some("https://img/p")),
        )
        .await
        .unwrap();

        // Reconnect with a fresh connection pool: equivalent to process restart
        // because idempotency state lives only in PostgreSQL.
        let restarted = test.reconnect().await;
        let replayed = call_ledger(
            &restarted,
            "1",
            UserRole::Admin,
            10,
            ledger_payload("75.5", "bank", &k, Some("https://img/p")),
        )
        .await
        .unwrap();
        assert_eq!(replayed, original);
        assert_eq!(count(&restarted, "trader_ledger_entries").await, 1);
        assert_eq!(count(&restarted, "trader_payments").await, 1);
        assert_eq!(count(&restarted, "payment_idempotency_keys").await, 1);

        // A genuinely new identical payment uses a new client key and succeeds.
        let second = call_ledger(
            &restarted,
            "1",
            UserRole::Admin,
            10,
            ledger_payload("75.50", "bank", &key(), Some("https://img/p")),
        )
        .await
        .unwrap();
        assert_ne!(second["id"], original["id"]);
        assert_eq!(count(&restarted, "trader_ledger_entries").await, 2);
        assert_eq!(count(&restarted, "payment_idempotency_keys").await, 2);
        let _ = restarted.close().await;
        test.cleanup().await;
    }

    #[tokio::test]
    async fn legacy_payment_replays_authenticated_actor_and_preserves_history() {
        let Some(test) = TestDb::new().await else {
            return;
        };
        let k = key();
        let payload = legacy_payload(1, "250.00", "TXN-123", &k);
        let original = call_legacy(&test.db, "1", payload.clone())
            .await
            .expect("legacy payment succeeds");
        assert_eq!(original["amount"], "250.00");
        assert_eq!(count(&test.db, "trader_payments").await, 1);
        assert_eq!(count(&test.db, "ledger_entries").await, 2);
        assert_eq!(count(&test.db, "payment_idempotency_keys").await, 1);

        // Server used JWT subject 1, not payload.created_by = 999.
        use sea_orm::{DbBackend, Statement};
        let payout_actor = test
            .db
            .query_one(Statement::from_string(
                DbBackend::Postgres,
                "SELECT created_by FROM trader_payments LIMIT 1".to_string(),
            ))
            .await
            .unwrap()
            .unwrap()
            .try_get::<Option<i32>>("", "created_by")
            .unwrap();
        assert_eq!(payout_actor, Some(1));
        let ledger_actors = test
            .db
            .query_all(Statement::from_string(
                DbBackend::Postgres,
                "SELECT created_by FROM ledger_entries".to_string(),
            ))
            .await
            .unwrap();
        for row in ledger_actors {
            let actor: i32 = row.try_get("", "created_by").unwrap();
            assert_eq!(actor, 1);
        }

        // Retry across a fresh connection with a different spoofed created_by
        // still replays the same row because created_by is not part of payload.
        let restarted = test.reconnect().await;
        let mut retry = payload.clone();
        retry.created_by = 42;
        let replayed = call_legacy(&restarted, "1", retry).await.unwrap();
        assert_eq!(replayed, original);
        assert_eq!(count(&restarted, "trader_payments").await, 1);
        assert_eq!(count(&restarted, "ledger_entries").await, 2);

        // A different key allows a genuine second payment.
        let second = call_legacy(
            &restarted,
            "1",
            legacy_payload(1, "250.00", "TXN-123", &key()),
        )
        .await
        .unwrap();
        assert_ne!(second["payment_id"], original["payment_id"]);
        assert_eq!(count(&restarted, "trader_payments").await, 2);
        assert_eq!(count(&restarted, "ledger_entries").await, 4);
        let _ = restarted.close().await;
        test.cleanup().await;
    }

    #[tokio::test]
    async fn authorization_validation_and_nonpositive_amounts_fail_before_any_db_write() {
        let Some(test) = TestDb::new().await else {
            return;
        };
        let k = key();

        let denied = call_ledger(
            &test.db,
            "3",
            UserRole::Trader,
            10,
            ledger_payload("10", "cash", &k, None),
        )
        .await;
        assert_eq!(denied.map(|_| ()), Err(StatusCode::FORBIDDEN));

        let keyless = call_ledger(
            &test.db,
            "1",
            UserRole::Admin,
            10,
            CreateTraderPaymentPayload {
                amount: "10".parse().unwrap(),
                payment_mode: "cash".into(),
                screenshot_url: None,
                idempotency_key: None,
            },
        )
        .await;
        assert_eq!(keyless.map(|_| ()), Err(StatusCode::BAD_REQUEST));

        let mut legacy_keyless = legacy_payload(1, "10", "TXN", &k);
        legacy_keyless.idempotency_key = None;
        assert_eq!(
            call_legacy(&test.db, "1", legacy_keyless).await.map(|_| ()),
            Err(StatusCode::BAD_REQUEST)
        );
        for amount in ["0", "-5"] {
            assert_eq!(
                call_legacy(&test.db, "1", legacy_payload(1, amount, "TXN", &k))
                    .await
                    .map(|_| ()),
                Err(StatusCode::BAD_REQUEST)
            );
        }

        assert_eq!(count(&test.db, "trader_ledger_entries").await, 0);
        assert_eq!(count(&test.db, "trader_payments").await, 0);
        assert_eq!(count(&test.db, "ledger_entries").await, 0);
        assert_eq!(count(&test.db, "payment_idempotency_keys").await, 0);
        test.cleanup().await;
    }
}
