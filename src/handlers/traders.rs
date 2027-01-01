use crate::consts::{CASH_ACCOUNT_ID, RECEIVABLE_ACCOUNT_ID};
use crate::handlers::payment_idempotency::{
    claim_payment, complete_and_commit, legacy_payment_fingerprint, parse_actor_id,
    parse_idempotency_key, rollback, ClaimOutcome, PaymentClaim, ENDPOINT_LEGACY_TRADER_PAYMENT,
};
use crate::handlers::purchases::{internal_error, update_account_balances};
use crate::models::{CreateTraderPayment, TraderLedgerEntry, TraderReceivable};
use axum::extract::{Extension, Path, State};
use axum::response::IntoResponse;
use axum::Json;
use chrono::Utc;
use entity::sea_orm_active_enums::PaymentType;
use entity::{batch_sales, ledger_entries, trader_payments};
use reqwest::StatusCode;
use sea_orm::ActiveValue::Set;
use sea_orm::QueryFilter;
use sea_orm::QueryOrder;
use sea_orm::{ActiveModelTrait, DbBackend, Statement};
use sea_orm::{ColumnTrait, TransactionTrait};
use sea_orm::{DatabaseConnection, EntityTrait};
use uuid::Uuid;

pub async fn create_trader_payment(
    State(db): State<DatabaseConnection>,
    Extension(sub): Extension<String>,
    Json(payload): Json<CreateTraderPayment>,
) -> Result<Json<trader_payments::Model>, StatusCode> {
    // Global auth middleware has already authenticated the caller; this handler
    // uses the authenticated subject for the idempotency scope and receipt actor
    // rather than taking on broader role policy here (deferred #02 work).
    let actor_id = parse_actor_id(&sub)?;
    let idempotency_key = parse_idempotency_key(payload.idempotency_key.as_deref())?;
    if payload.amount <= sea_orm::prelude::Decimal::ZERO {
        return Err(StatusCode::BAD_REQUEST);
    }

    // NOTE: legacy web receipts are intentionally not mirrored into
    // `trader_ledger_entries`. Linked app traders can also have pre-cutover
    // legacy debt, and a legacy receipt has no allocation link to distinguish
    // which debt it settles. See TRADER_CREDIT_COLLECTIONS.md before changing
    // this path.
    let request_hash = legacy_payment_fingerprint(&payload);
    let claim = PaymentClaim {
        actor_id,
        endpoint: ENDPOINT_LEGACY_TRADER_PAYMENT,
        idempotency_key,
        trader_id: payload.trader_id,
        request_hash,
    };

    let (txn, claim_id) = match claim_payment(&db, &claim).await? {
        ClaimOutcome::Replay { result_id } => {
            let payment = trader_payments::Entity::find_by_id(result_id)
                .one(&db)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?;
            return Ok(Json(payment));
        }
        ClaimOutcome::Claimed { txn, claim_id } => (txn, claim_id),
    };

    let effect = async {
        let txn_group_id = Uuid::new_v4();
        let payment = insert_trader_payment_record(
            &txn,
            payload.trader_id,
            payload.amount,
            payload.payment_date,
            payload.payment_mode.clone(),
            payload.reference_number.clone(),
            payload.notes.clone(),
            Some(actor_id),
            txn_group_id,
        )
        .await?;

        post_trader_payment_journal(
            &txn,
            payload.trader_id,
            payload.amount,
            payload.payment_date,
            payment.payment_id,
            txn_group_id,
            payload.reference_number.clone(),
            actor_id,
            sea_orm::prelude::Decimal::ZERO,
        )
        .await?;
        Ok::<_, StatusCode>(payment)
    }
    .await;

    match effect {
        Ok(payment) => {
            let result_id = payment.payment_id;
            complete_and_commit(txn, claim_id, result_id).await?;
            Ok(Json(payment))
        }
        Err(status) => {
            rollback(txn).await;
            Err(status)
        }
    }
}

/// Insert the legacy receipt row (`trader_payments`) used by both the web route
/// and app-ledger collections.
pub(crate) async fn insert_trader_payment_record<C: TransactionTrait + sea_orm::ConnectionTrait>(
    txn: &C,
    trader_id: i32,
    amount: sea_orm::prelude::Decimal,
    payment_date: chrono::NaiveDate,
    payment_mode: Option<String>,
    reference_number: Option<String>,
    notes: Option<String>,
    created_by: Option<i32>,
    txn_group_id: Uuid,
) -> Result<trader_payments::Model, StatusCode> {
    let new_payment = trader_payments::ActiveModel {
        trader_id: Set(trader_id),
        amount: Set(amount),
        payment_date: Set(payment_date),
        payment_mode: Set(payment_mode),
        reference_number: Set(reference_number),
        notes: Set(notes),
        created_by: Set(created_by),
        txn_group_id: Set(Some(txn_group_id)),
        created_at: Set(Utc::now().into()),
        ..Default::default()
    };

    new_payment
        .insert(txn)
        .await
        .map_err(internal_error("insert trader payment"))
}

/// Post a collection (Dr pooled 101 / Cr receivable 110 and/or advances 113).
/// Update all affected accounts. Cash and bank both use the existing pooled 101
/// account; the channel is preserved on the receipt rows.
pub(crate) async fn post_trader_payment_journal<C: TransactionTrait + sea_orm::ConnectionTrait>(
    txn: &C,
    trader_id: i32,
    amount: sea_orm::prelude::Decimal,
    payment_date: chrono::NaiveDate,
    payment_id: i32,
    txn_group_id: Uuid,
    reference_number: Option<String>,
    created_by: i32,
    advance: sea_orm::prelude::Decimal,
) -> Result<(), StatusCode> {
    use crate::consts::CUSTOMER_ADVANCES_ACCOUNT_ID;
    let cash_account_id = CASH_ACCOUNT_ID;
    let mut changes = vec![(cash_account_id, amount, true)];
    for (account, credit, label) in [
        (RECEIVABLE_ACCOUNT_ID, amount - advance, "Received"),
        (CUSTOMER_ADVANCES_ACCOUNT_ID, advance, "Advance"),
    ] {
        if credit.is_zero() {
            continue;
        }
        changes.push((account, credit, false));
        let receipt_credit = ledger_entries::ActiveModel {
            account_id: Set(account),
            debit: Set(None),
            credit: Set(Some(credit)),
            txn_date: Set(payment_date),
            reference_table: Set(Some("trader_payments".into())),
            reference_id: Set(Some(payment_id)),
            narration: Set(Some(format!("{label} from Trader #{}", trader_id))),
            txn_group_id: Set(txn_group_id),
            created_at: Set(Utc::now().into()),
            created_by: Set(Some(created_by)),
            ..Default::default()
        };

        receipt_credit
            .insert(txn)
            .await
            .map_err(internal_error("insert receipt credit"))?;
    }

    let cash_entry = ledger_entries::ActiveModel {
        account_id: Set(cash_account_id),
        credit: Set(None),
        debit: Set(Some(amount)),
        txn_date: Set(payment_date),
        reference_table: Set(Some("trader_payments".into())),
        reference_id: Set(Some(payment_id)),
        narration: Set(Some(format!("Payment Ref: {:?}", reference_number))),
        txn_group_id: Set(txn_group_id),
        created_at: Set(Utc::now().into()),
        created_by: Set(Some(created_by)),
        ..Default::default()
    };

    cash_entry
        .insert(txn)
        .await
        .map_err(internal_error("insert ledger credit"))?;

    update_account_balances(txn, changes).await?;
    Ok(())
}

pub async fn get_trader_receivables(
    State(db): State<DatabaseConnection>,
    Path(trader_id): Path<i32>,
) -> Result<Json<Vec<TraderReceivable>>, StatusCode> {
    let voided = crate::handlers::batch_sales::voided_sale_ids(&db)
        .await
        .map_err(|e| {
            tracing::error!("Failed to fetch batch sale voids: {:?}", e);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let mut query = batch_sales::Entity::find()
        .filter(batch_sales::Column::TraderId.eq(trader_id))
        .filter(batch_sales::Column::PaymentType.eq(PaymentType::Receivable));
    if !voided.is_empty() {
        query = query.filter(batch_sales::Column::Id.is_not_in(voided));
    }
    let payables = query
        .order_by_desc(batch_sales::Column::CreatedAt)
        .all(&db)
        .await
        .map_err(|e| {
            tracing::error!("Failed to fetch trader receivables: {:?}", e);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;

    let response: Vec<TraderReceivable> = payables
        .into_iter()
        .map(|p| TraderReceivable {
            id: p.id,
            batch_id: p.batch_id,
            item_code: p.item_code,
            quantity: p.quantity,
            total_cost: p.value,
            sale_date: p.sale_date,
        })
        .collect();

    Ok(Json(response))
}

pub async fn get_trader_payments(
    State(db): State<DatabaseConnection>,
    Path(id): Path<i32>,
) -> Result<Json<Vec<trader_payments::Model>>, StatusCode> {
    tracing::info!("Fetching payments for trader ID: {}", id);
    match trader_payments::Entity::find()
        .filter(trader_payments::Column::TraderId.eq(id))
        .order_by_desc(trader_payments::Column::PaymentDate)
        .all(&db)
        .await
    {
        Ok(data) => Ok(Json(data)),
        Err(e) => {
            eprintln!("Failed to fetch supplier payments: {}", e);
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

pub async fn get_trader_ledger_handler(
    State(db): State<DatabaseConnection>,
    Path(trader_id): Path<i32>,
) -> impl IntoResponse {
    // SQL Breakdown:
    // 1. Select BATCH_SALES.
    //    We treat Sales Value as POSITIVE (+) (Trader owes us money).
    // 2. UNION ALL
    // 3. Select TRADER_PAYMENTS.
    //    We treat Payments as NEGATIVE (-) (Reduces the debt).

    let sql = r#"
        SELECT 
            sale_date AS date,
            CONCAT('Sale - ', item_code) AS description,
            CONCAT('BSID-', id) AS reference,
            value AS amount,
            CAST(payment_type AS TEXT) AS entry_type
        FROM batch_sales 
        WHERE trader_id = $1
          AND NOT EXISTS (
              SELECT 1 FROM batch_sale_voids v WHERE v.sale_id = batch_sales.id
          )

        UNION ALL

        SELECT 
            payment_date AS date,
            CONCAT('Payment - ', COALESCE(payment_mode, 'Unknown')) AS description,
            COALESCE(reference_number, CONCAT('TPID-', payment_id)) AS reference,
            (amount * -1) AS amount, -- Negate payment to decrease balance
            'SETTLEMENT' AS entry_type
        FROM trader_payments 
        WHERE trader_id = $1

        ORDER BY date DESC, reference DESC
    "#;

    // We can use any entity as the anchor for raw_sql,
    // but batch_sales is semantically appropriate here.
    let result = batch_sales::Entity::find()
        .from_raw_sql(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            vec![trader_id.into()],
        ))
        .into_model::<TraderLedgerEntry>()
        .all(&db)
        .await;

    match result {
        Ok(ledger) => Json(ledger).into_response(),
        Err(e) => {
            eprintln!("Trader Ledger Error: {}", e);
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}
