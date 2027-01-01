use crate::consts::RECEIVABLE_ACCOUNT_ID;
use crate::consts::REVENUE_ACCOUNT_ID;
use crate::consts::{CASH_ACCOUNT_ID, CUSTOMER_ADVANCES_ACCOUNT_ID};
use crate::handlers::bird_ledger::{
    apply_bird_movement, lock_reconciled_batch, reverse_if_ledgered, BirdLedgerError,
    BirdMovementInput, BirdMovementKind,
};
use crate::handlers::purchases::internal_error;
use crate::handlers::purchases::{update_account_balance, update_account_balances};
use crate::handlers::trader_app::order_status_str;
use crate::models::{BatchSaleVoidQuery, BatchSaleVoidView, CreateBatchSale, VoidBatchSalePayload};
use axum::{
    extract::{Extension, Path, Query, State},
    Json,
};
use chrono::Utc;
use entity::batch_allocation_lines;
use entity::batch_closure_summary;
use entity::batch_sale_voids;
use entity::batch_sales;
use entity::batches;
use entity::ledger_entries;
use entity::sea_orm_active_enums::{LedgerEntryType, OrderStatus, PaymentType, UserRole};
use entity::stock_returns;
use entity::{app_traders, audit_log, orders, trader_ledger_entries};
use num_traits::ToPrimitive;
use reqwest::StatusCode;
use sea_orm::prelude::Decimal;
use sea_orm::ActiveModelTrait;
use sea_orm::ActiveValue::Set;
use sea_orm::ColumnTrait;
use sea_orm::ConnectionTrait;
use sea_orm::DatabaseConnection;
use sea_orm::DatabaseTransaction;
use sea_orm::DbBackend;
use sea_orm::EntityTrait;
use sea_orm::QueryFilter;
use sea_orm::QueryOrder;
use sea_orm::QuerySelect;
use sea_orm::Statement;
use sea_orm::TransactionTrait;
use uuid::Uuid;

pub(crate) async fn compute_total_expenses(
    conn: &impl sea_orm::ConnectionTrait,
    batch_id: i32,
) -> Result<Decimal, sea_orm::DbErr> {
    let allocation_lines = batch_allocation_lines::Entity::find()
        .filter(batch_allocation_lines::Column::BatchId.eq(batch_id))
        .all(conn)
        .await?;
    let allocated_total: Decimal = allocation_lines.iter().map(|l| l.line_value).sum();

    let returns = stock_returns::Entity::find()
        .filter(stock_returns::Column::BatchId.eq(batch_id))
        .all(conn)
        .await?;
    let returns_total: Decimal = returns.iter().map(|r| r.return_value).sum();

    Ok(allocated_total - returns_total)
}

/// Sale ids that have an audited void. Active totals/reporting queries exclude
/// these rows while the original sale, journal and payments stay in place.
pub(crate) async fn voided_sale_ids<C: ConnectionTrait>(
    conn: &C,
) -> Result<Vec<i32>, sea_orm::DbErr> {
    Ok(batch_sale_voids::Entity::find()
        .all(conn)
        .await?
        .into_iter()
        .map(|v| v.sale_id)
        .collect())
}

use super::credit_limit::{self, Approval, Exception};

pub async fn approve_direct_sale(
    State(db): State<DatabaseConnection>,
    Extension(sub): Extension<String>,
    Json(request): Json<Approval<CreateBatchSale>>,
) -> Result<Json<batch_sales::Model>, StatusCode> {
    let (sale, approval) = request.split()?;
    if sale.app_trader_id.is_none() || sale.payment_type != PaymentType::Receivable {
        return Err(StatusCode::BAD_REQUEST);
    }
    sell(db, sub, sale, Some(approval)).await
}

pub async fn create_batch_sale(
    State(db): State<DatabaseConnection>,
    Extension(sub): Extension<String>,
    Json(payload): Json<CreateBatchSale>,
) -> Result<Json<batch_sales::Model>, StatusCode> {
    sell(db, sub, payload, None).await
}

async fn sell(
    db: DatabaseConnection,
    sub: String,
    payload: CreateBatchSale,
    approval: Option<Exception>,
) -> Result<Json<batch_sales::Model>, StatusCode> {
    let actor_id = sub.parse::<i32>().map_err(|_| StatusCode::UNAUTHORIZED)?;
    let txn = db.begin().await.map_err(|err| {
        eprintln!("Failed to start transaction: {:?}", err);
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    let sale_birds = whole_positive_i32(payload.quantity).map_err(|_| StatusCode::BAD_REQUEST)?;
    lock_reconciled_batch(&txn, payload.batch_id)
        .await
        .map_err(|e| bird_error_status(&e))?;
    // Sale values have unrestricted scale, while journal and debit rows store paise.
    // Round once so a later exact reversal always matches the posted amount.
    let computed_value = payload
        .avg_weight
        .checked_mul(payload.rate)
        .map(crate::consts::round_money)
        .ok_or(StatusCode::BAD_REQUEST)?;
    if payload.avg_weight <= Decimal::ZERO
        || payload.rate <= Decimal::ZERO
        || computed_value <= Decimal::ZERO
    {
        return Err(StatusCode::BAD_REQUEST);
    }

    // When the sale is made to an app trader (mobile-app user), resolve the
    // legacy trader via linked_trader_id (batch_sales.trader_id FKs to
    // `traders`). The app trader id is recorded separately for attribution.
    let (trader_id, app_trader_id, advance_applied) =
        if let Some(app_trader_id) = payload.app_trader_id {
            let (app_trader, applied) = if payload.payment_type == PaymentType::Receivable {
                credit_limit::check(&txn, app_trader_id, computed_value, approval.as_ref()).await?
            } else {
                (
                    app_traders::Entity::find_by_id(app_trader_id)
                        .one(&txn)
                        .await
                        .map_err(|err| {
                            eprintln!("Failed to fetch app trader {}: {:?}", app_trader_id, err);
                            StatusCode::INTERNAL_SERVER_ERROR
                        })?
                        .ok_or_else(|| {
                            eprintln!("App trader {} not found", app_trader_id);
                            StatusCode::NOT_FOUND
                        })?,
                    Decimal::ZERO,
                )
            };
            let linked = app_trader.linked_trader_id.ok_or_else(|| {
                eprintln!("App trader {} has no linked legacy trader", app_trader_id);
                StatusCode::BAD_REQUEST
            })?;
            (linked, Some(app_trader_id), applied)
        } else {
            // A linked customer cannot bypass their ceiling via the legacy selector.
            if payload.payment_type == PaymentType::Receivable
                && app_traders::Entity::find()
                    .filter(app_traders::Column::LinkedTraderId.eq(payload.trader_id))
                    .filter(app_traders::Column::CreditLimit.is_not_null())
                    .one(&txn)
                    .await
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                    .is_some()
            {
                return Err(StatusCode::CONFLICT);
            }
            (payload.trader_id, None, Decimal::ZERO)
        };

    let new_sale = batch_sales::ActiveModel {
        item_code: Set(payload.item_code),
        batch_id: Set(payload.batch_id),
        trader_id: Set(trader_id),
        app_trader_id: Set(app_trader_id),
        // Direct sales are never linked to an order; only supervisor close
        // writes batch_sales.order_id.
        order_id: Set(None),
        sale_origin: Set(Some("DIRECT".to_string())),
        avg_weight: Set(payload.avg_weight),
        rate: Set(payload.rate),
        quantity: Set(payload.quantity),
        value: Set(computed_value),
        payment_type: Set(payload.payment_type),
        sale_date: Set(payload.sale_date),
        ..Default::default()
    };

    let inserted_sale = new_sale.insert(&txn).await.map_err(|err| {
        eprintln!("Failed to insert batch sale: {:?}", err);
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    if let Some(approval) = approval {
        approval.record(&txn, &inserted_sale, actor_id).await?;
    }
    // Deduct live birds through the shared append-only ledger. Any failure
    // rolls back the sale, trader debit, ledger entries and summary together.
    if let Err(e) = apply_bird_movement(
        &txn,
        BirdMovementInput {
            batch_id: payload.batch_id,
            kind: BirdMovementKind::Sale,
            delta: -sale_birds,
            movement_date: payload.sale_date,
            actor_id: Some(actor_id),
            source_table: "batch_sales",
            source_id: inserted_sale.id,
            reverses_movement_id: None,
            notes: format!("Sale #{} of {} birds", inserted_sale.id, sale_birds),
        },
    )
    .await
    {
        eprintln!("Failed to record bird sale movement: {}", e);
        let _ = txn.rollback().await;
        return Err(bird_error_status(&e));
    }

    // For receivable sales to an app trader, post a debit to their per-trader
    // ledger so the sale shows up in the trader/supervisor mobile apps. The
    // explicit batch_sale_id is what a later void uses to identify this debit
    // without fuzzy matching.
    if let Some(app_trader_id) = inserted_sale.app_trader_id {
        if inserted_sale.payment_type == PaymentType::Receivable {
            let ledger_entry = trader_ledger_entries::ActiveModel {
                trader_id: Set(app_trader_id),
                order_id: Set(None),
                batch_sale_id: Set(Some(inserted_sale.id)),
                entry_type: Set(LedgerEntryType::Debit),
                amount: Set(inserted_sale.value),
                payment_mode: Set(None),
                screenshot_url: Set(None),
                ..Default::default()
            };
            ledger_entry.insert(&txn).await.map_err(|err| {
                eprintln!(
                    "Failed to insert trader ledger debit for sale {}: {:?}",
                    inserted_sale.id, err
                );
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
        }
    }

    if let Err(err_status) =
        insert_batch_sales_ledger_entries(&txn, &inserted_sale, actor_id, advance_applied).await
    {
        eprintln!("Failed to insert ledger entries for sale: {:?}", err_status);
        txn.rollback().await.ok();
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }

    if let Err(err) = update_batch_financials(&txn, payload.batch_id, computed_value).await {
        eprintln!("Failed to update batch financials: {:?}", err);
        txn.rollback().await.ok();
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }

    txn.commit().await.map_err(|err| {
        eprintln!("Failed to commit transaction: {:?}", err);
        StatusCode::INTERNAL_SERVER_ERROR
    })?;

    Ok(Json(inserted_sale))
}

pub(crate) async fn update_batch_financials(
    txn: &sea_orm::DatabaseTransaction,
    batch_id: i32,
    added_value: Decimal,
) -> Result<(), sea_orm::DbErr> {
    if let Some(summary) = batch_closure_summary::Entity::find()
        .filter(batch_closure_summary::Column::BatchId.eq(batch_id))
        .lock_exclusive()
        .one(txn)
        .await?
    {
        let batch = batches::Entity::find_by_id(batch_id)
            .one(txn)
            .await?
            .ok_or_else(|| sea_orm::DbErr::Custom(format!("Batch {} not found", batch_id)))?;
        let mut active: batch_closure_summary::ActiveModel = summary.into();
        let new_revenue = active.revenue.unwrap() + added_value;
        let total_expenses = compute_total_expenses(txn, batch_id).await?;
        active.revenue = Set(new_revenue);
        active.gross_profit = Set(new_revenue - total_expenses);
        // Summary stock is derived from the authoritative live stock; it is
        // never decremented from a stale client payload.
        active.available_chicken_count = Set(batch.current_bird_count);
        active.initial_chicken_count = Set(batch.initial_bird_count);

        active.update(txn).await?;
    }

    Ok(())
}

fn bird_error_status(err: &BirdLedgerError) -> StatusCode {
    match err {
        BirdLedgerError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
        BirdLedgerError::InsufficientStock { .. }
        | BirdLedgerError::Unreconciled(_)
        | BirdLedgerError::DuplicateSource { .. }
        | BirdLedgerError::AlreadyReversed { .. } => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    }
}

pub async fn insert_batch_sales_ledger_entries<C: TransactionTrait + sea_orm::ConnectionTrait>(
    txn: &C,
    sale: &batch_sales::Model,
    created_by: i32,
    advance_applied: Decimal,
) -> Result<(), StatusCode> {
    let txn_group_id = Uuid::new_v4();
    let sale_value: Decimal = sale.value;

    // txn_date: use naive date (match your ledger_entries txn_date type)
    let txn_date = Utc::now().date_naive();

    let debit_account_id = match sale.payment_type {
        PaymentType::Cash => CASH_ACCOUNT_ID,
        PaymentType::Receivable => RECEIVABLE_ACCOUNT_ID,
        _ => {
            eprintln!(
                "Invalid or unsupported payment type: {:?}",
                sale.payment_type
            );
            return Err(StatusCode::BAD_REQUEST);
        }
    };

    // --- Debit: Cash/Receivable account (Asset) ---
    let debit_entry = ledger_entries::ActiveModel {
        account_id: Set(debit_account_id),
        debit: Set(Some(sale_value)),
        credit: Set(None),
        txn_date: Set(txn_date),
        reference_table: Set(Some("batch_sales".into())),
        reference_id: Set(Some(sale.id)),
        narration: Set(Some(format!("Sale for batch {}", sale.batch_id))),
        txn_group_id: Set(txn_group_id),
        created_at: Set(Utc::now().into()),
        created_by: Set(Some(created_by)),
        ..Default::default()
    };

    debit_entry
        .insert(txn)
        .await
        .map_err(internal_error("insert ledger debit for batch sale"))?;

    // --- Credit: Revenue account (Revenue) ---
    let credit_entry = ledger_entries::ActiveModel {
        account_id: Set(REVENUE_ACCOUNT_ID),
        debit: Set(None),
        credit: Set(Some(sale_value)),
        txn_date: Set(txn_date),
        reference_table: Set(Some("batch_sales".into())),
        reference_id: Set(Some(sale.id)),
        narration: Set(Some(format!(
            "Revenue from sale for batch {}",
            sale.batch_id
        ))),
        txn_group_id: Set(txn_group_id),
        created_at: Set(Utc::now().into()),
        created_by: Set(Some(created_by)),
        ..Default::default()
    };

    credit_entry
        .insert(txn)
        .await
        .map_err(internal_error("insert ledger credit for batch sale"))?;

    // --- Update account balances (ascending account id order) ---
    // Debit increases the asset (cash 101 or receivable 110); credit increases revenue 108.
    update_account_balances(
        txn,
        vec![
            (debit_account_id, sale_value, true),
            (REVENUE_ACCOUNT_ID, sale_value, false),
        ],
    )
    .await?;

    post_advance_transfer(
        txn,
        advance_applied,
        sale.id,
        txn_group_id,
        txn_date,
        created_by,
        false,
    )
    .await
}

// Preserve the immutable gross sale / exact inverse pair. The allocation has
// its own reference in the same group, so a later void can use today's debt.
async fn post_advance_transfer<C: TransactionTrait + ConnectionTrait>(
    txn: &C,
    amount: Decimal,
    id: i32,
    group: Uuid,
    date: chrono::NaiveDate,
    actor: i32,
    void: bool,
) -> Result<(), StatusCode> {
    if amount.is_zero() {
        return Ok(());
    }
    let (reference, note) = if void {
        ("batch_void_advances", "Restore advance on void")
    } else {
        ("batch_sale_advances", "Apply advance to sale")
    };
    let changes = vec![
        (RECEIVABLE_ACCOUNT_ID, amount, void),
        (CUSTOMER_ADVANCES_ACCOUNT_ID, amount, !void),
    ];
    for &(account, _, debit) in &changes {
        ledger_entries::ActiveModel {
            account_id: Set(account),
            debit: Set(debit.then_some(amount)),
            credit: Set((!debit).then_some(amount)),
            txn_date: Set(date),
            reference_table: Set(Some(reference.into())),
            reference_id: Set(Some(id)),
            narration: Set(Some(format!("{note} #{id}"))),
            txn_group_id: Set(group),
            created_at: Set(Utc::now().into()),
            created_by: Set(Some(actor)),
            ..Default::default()
        }
        .insert(txn)
        .await
        .map_err(internal_error("post advance transfer"))?;
    }
    update_account_balances(txn, changes).await
}

// ─── Audited sale voids ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OriginalLedgerSide {
    Debit,
    Credit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlannedReversalLeg {
    pub account_id: i32,
    pub debit: Option<Decimal>,
    pub credit: Option<Decimal>,
    pub original_side: OriginalLedgerSide,
}

impl PlannedReversalLeg {
    pub fn amount(&self) -> Decimal {
        self.debit.or(self.credit).unwrap_or_default()
    }

    /// True when the inverse posting is a debit (original was a credit).
    pub fn balance_is_debit(&self) -> bool {
        matches!(self.original_side, OriginalLedgerSide::Credit)
    }
}

pub(crate) fn authorize_void(role: &UserRole, sub: &str) -> Result<i32, StatusCode> {
    if *role != UserRole::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    sub.parse::<i32>().map_err(|_| StatusCode::UNAUTHORIZED)
}

pub(crate) fn authorize_void_history(role: &UserRole) -> Result<(), StatusCode> {
    if *role == UserRole::Admin {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

pub(crate) fn validate_void_reason(raw: &str) -> Result<String, StatusCode> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(trimmed.to_string())
}

pub(crate) fn whole_positive_i32(qty: Decimal) -> Result<i32, StatusCode> {
    if qty <= Decimal::ZERO {
        return Err(StatusCode::CONFLICT);
    }
    let value = qty.to_i32().ok_or(StatusCode::CONFLICT)?;
    if Decimal::from(value) != qty {
        return Err(StatusCode::CONFLICT);
    }
    Ok(value)
}

/// Validates the original sale journal and builds the exact inverse postings.
/// Fails closed on missing, unbalanced, multi-group, negative or mismatched
/// postings instead of guessing an account or amount.
pub(crate) fn plan_ledger_reversal(
    entries: &[ledger_entries::Model],
    sale_value: Decimal,
) -> Result<Vec<PlannedReversalLeg>, StatusCode> {
    if entries.len() != 2 || sale_value <= Decimal::ZERO {
        return Err(StatusCode::CONFLICT);
    }

    let group_id = entries[0].txn_group_id;
    if entries.iter().any(|e| e.txn_group_id != group_id) {
        return Err(StatusCode::CONFLICT);
    }

    let mut total_debit = Decimal::ZERO;
    let mut total_credit = Decimal::ZERO;
    let mut debit_account: Option<i32> = None;
    let mut credit_account: Option<i32> = None;

    for entry in entries {
        match (entry.debit, entry.credit) {
            (Some(debit), None) if debit > Decimal::ZERO => {
                if debit_account.replace(entry.account_id).is_some() {
                    return Err(StatusCode::CONFLICT);
                }
                total_debit += debit;
            }
            (None, Some(credit)) if credit > Decimal::ZERO => {
                if credit_account.replace(entry.account_id).is_some() {
                    return Err(StatusCode::CONFLICT);
                }
                total_credit += credit;
            }
            _ => return Err(StatusCode::CONFLICT),
        }
    }

    if total_debit != total_credit
        || total_debit != sale_value
        || debit_account.is_none()
        || credit_account.is_none()
        || debit_account == credit_account
    {
        return Err(StatusCode::CONFLICT);
    }

    let mut legs = Vec::with_capacity(entries.len());
    for entry in entries {
        match (entry.debit, entry.credit) {
            (Some(debit), None) => legs.push(PlannedReversalLeg {
                account_id: entry.account_id,
                debit: None,
                credit: Some(debit),
                original_side: OriginalLedgerSide::Debit,
            }),
            (None, Some(credit)) => legs.push(PlannedReversalLeg {
                account_id: entry.account_id,
                debit: Some(credit),
                credit: None,
                original_side: OriginalLedgerSide::Credit,
            }),
            _ => return Err(StatusCode::CONFLICT),
        }
    }

    Ok(legs)
}

/// Void date per order-linked sale for a trader, used by the app ledger to
/// keep the original order debit visible in history and append a compensating
/// reversal on the actual void date.
pub(crate) struct OrderSaleVoidRow {
    pub order_id: i32,
    pub voided_at: sea_orm::prelude::DateTimeWithTimeZone,
}

pub(crate) async fn order_sale_voids_for_trader<C: ConnectionTrait>(
    conn: &C,
    trader_id: i32,
) -> Result<Vec<OrderSaleVoidRow>, sea_orm::DbErr> {
    let rows = conn
        .query_all(Statement::from_sql_and_values(
            DbBackend::Postgres,
            r#"
            SELECT s.order_id, v.voided_at
            FROM batch_sale_voids v
            JOIN batch_sales s ON s.id = v.sale_id
            JOIN orders o ON o.order_id = s.order_id
            WHERE s.order_id IS NOT NULL
              AND o.trader_id = $1
            ORDER BY v.voided_at ASC, v.void_id ASC
            "#,
            vec![trader_id.into()],
        ))
        .await?;

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(OrderSaleVoidRow {
            order_id: row.try_get("", "order_id")?,
            voided_at: row.try_get("", "voided_at")?,
        });
    }
    Ok(out)
}

async fn lock_row_no_key(
    txn: &DatabaseTransaction,
    sql: &'static str,
    id: i32,
    operation: &'static str,
) -> Result<bool, StatusCode> {
    let row = txn
        .query_one(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            vec![id.into()],
        ))
        .await
        .map_err(internal_error(operation))?;
    Ok(row.is_some())
}

enum VoidOrigin {
    Order(orders::Model),
    DirectAppDebit { app_trader_id: i32, amount: Decimal },
    DirectAppNoDebit,
    DirectLegacy,
}

async fn void_batch_sale_in_txn(
    txn: &DatabaseTransaction,
    sale_id: i32,
    actor_id: i32,
    reason: &str,
) -> Result<batch_sale_voids::Model, StatusCode> {
    // 0. Discover the owning batch without locking, then acquire locks in the
    // shared order: batch -> sale -> order -> trader -> accounts ascending -> summary.
    // Take the final stock lock up front so a void never needs a lock
    // upgrade while holding the journal accounts.
    let batch_id: i32 = {
        let row = txn
            .query_one(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT batch_id FROM batch_sales WHERE id = $1",
                vec![sale_id.into()],
            ))
            .await
            .map_err(internal_error("read batch id for sale void"))?;
        let row = row.ok_or(StatusCode::NOT_FOUND)?;
        row.try_get("", "batch_id")
            .map_err(internal_error("decode batch id for sale void"))?
    };

    lock_reconciled_batch(txn, batch_id)
        .await
        .map_err(|e| bird_error_status(&e))?;

    if !lock_row_no_key(
        txn,
        "SELECT id FROM batch_sales WHERE id = $1 FOR NO KEY UPDATE",
        sale_id,
        "lock batch sale for void",
    )
    .await?
    {
        return Err(StatusCode::NOT_FOUND);
    }

    let sale = batch_sales::Entity::find_by_id(sale_id)
        .one(txn)
        .await
        .map_err(internal_error("fetch locked batch sale for void"))?
        .ok_or(StatusCode::NOT_FOUND)?;
    if sale.batch_id != batch_id {
        return Err(StatusCode::CONFLICT);
    }

    // One void per sale. A repeat attempt is a conflict, never a second reversal.
    if batch_sale_voids::Entity::find()
        .filter(batch_sale_voids::Column::SaleId.eq(sale_id))
        .one(txn)
        .await
        .map_err(internal_error("check existing batch sale void"))?
        .is_some()
    {
        return Err(StatusCode::CONFLICT);
    }

    if !matches!(
        sale.payment_type,
        PaymentType::Cash | PaymentType::Receivable
    ) {
        return Err(StatusCode::CONFLICT);
    }

    // 1. Classify provenance strictly. New direct sales are explicitly marked
    // DIRECT; supervisor sales carry order_id (and ORDER). Pre-cutover rows
    // with NULL origin and no order link are refused instead of guessed.
    let order_id = sale.order_id;
    let origin_tag = sale.sale_origin.as_deref();
    if let Some(tag) = origin_tag {
        if tag != "DIRECT" && tag != "ORDER" {
            return Err(StatusCode::CONFLICT);
        }
    }
    if order_id.is_some() {
        if origin_tag == Some("DIRECT") {
            return Err(StatusCode::CONFLICT);
        }
    } else if origin_tag != Some("DIRECT") {
        // Covers NULL origin legacy sales (including pre-04 order sales whose
        // app-trader link may since have drifted) and inconsistent ORDER tags.
        return Err(StatusCode::CONFLICT);
    }

    // 2. Lock the order (if linked) before validating origin links.
    let locked_order = if let Some(order_id) = order_id {
        if !lock_row_no_key(
            txn,
            "SELECT order_id FROM orders WHERE order_id = $1 FOR NO KEY UPDATE",
            order_id,
            "lock linked order for sale void",
        )
        .await?
        {
            return Err(StatusCode::CONFLICT);
        }
        Some(
            orders::Entity::find_by_id(order_id)
                .one(txn)
                .await
                .map_err(internal_error("fetch locked order for sale void"))?
                .ok_or(StatusCode::CONFLICT)?,
        )
    } else {
        None
    };

    // 3. Validate the original sale journal, then plan exact inverses.
    // Original journal rows are immutable after posting (voids append new rows).
    let original_entries = ledger_entries::Entity::find()
        .filter(ledger_entries::Column::ReferenceTable.eq(Some("batch_sales".to_string())))
        .filter(ledger_entries::Column::ReferenceId.eq(Some(sale_id)))
        .order_by_asc(ledger_entries::Column::EntryId)
        .all(txn)
        .await
        .map_err(internal_error("read original sale ledger entries"))?;
    let reversal_legs = plan_ledger_reversal(&original_entries, sale.value)?;

    // 4. Identify the sale's origin and validate its linked debt exactly.
    let origin = if let Some(order) = locked_order {
        if order.status != OrderStatus::Confirmed {
            return Err(StatusCode::CONFLICT);
        }
        if order.batch_id != sale.batch_id
            || order.total_amount != Some(sale.value)
            || order.actual_birds.map(Decimal::from) != Some(sale.quantity)
            || order.entry_rate != Some(sale.rate)
        {
            return Err(StatusCode::CONFLICT);
        }
        if let Some(app_trader_id) = sale.app_trader_id {
            if app_trader_id != order.trader_id {
                return Err(StatusCode::CONFLICT);
            }
        } else {
            // Older explicit order links without app_trader_id: require the
            // current link to match the sale's legacy trader.
            let app_trader = app_traders::Entity::find_by_id(order.trader_id)
                .one(txn)
                .await
                .map_err(internal_error("load order trader for sale void"))?
                .ok_or(StatusCode::CONFLICT)?;
            if app_trader.linked_trader_id != Some(sale.trader_id) {
                return Err(StatusCode::CONFLICT);
            }
        }
        // Order-linked sales are billed from the confirmed order. A linked
        // manual app-ledger row would make the reversal ambiguous/double.
        let linked_manual = trader_ledger_entries::Entity::find()
            .filter(trader_ledger_entries::Column::BatchSaleId.eq(Some(sale_id)))
            .all(txn)
            .await
            .map_err(internal_error("check manual debit on order sale"))?;
        if !linked_manual.is_empty() {
            return Err(StatusCode::CONFLICT);
        }
        VoidOrigin::Order(order)
    } else if let Some(app_trader_id) = sale.app_trader_id {
        let linked = trader_ledger_entries::Entity::find()
            .filter(trader_ledger_entries::Column::BatchSaleId.eq(Some(sale_id)))
            .order_by_asc(trader_ledger_entries::Column::Id)
            .all(txn)
            .await
            .map_err(internal_error("read linked manual app debit"))?;
        if sale.payment_type == PaymentType::Receivable {
            if linked.len() != 1 {
                return Err(StatusCode::CONFLICT);
            }
            let debit = &linked[0];
            if debit.trader_id != app_trader_id
                || debit.order_id.is_some()
                || debit.entry_type != LedgerEntryType::Debit
                || debit.amount != sale.value
            {
                return Err(StatusCode::CONFLICT);
            }
            VoidOrigin::DirectAppDebit {
                app_trader_id,
                amount: debit.amount,
            }
        } else {
            if !linked.is_empty() {
                return Err(StatusCode::CONFLICT);
            }
            VoidOrigin::DirectAppNoDebit
        }
    } else {
        // Explicit new direct sale to a legacy trader (no app trader debit).
        let linked = trader_ledger_entries::Entity::find()
            .filter(trader_ledger_entries::Column::BatchSaleId.eq(Some(sale_id)))
            .all(txn)
            .await
            .map_err(internal_error(
                "check unexpected manual debit on direct sale",
            ))?;
        if !linked.is_empty() {
            return Err(StatusCode::CONFLICT);
        }
        VoidOrigin::DirectLegacy
    };

    // 5. Lock all affected accounts in ascending id order.
    let mut account_ids: Vec<i32> = reversal_legs.iter().map(|l| l.account_id).collect();
    let trader_id = match &origin {
        VoidOrigin::Order(order) => Some(order.trader_id),
        VoidOrigin::DirectAppDebit { app_trader_id, .. } => Some(*app_trader_id),
        _ => None,
    };
    let restored = if let Some(id) = trader_id {
        let (_, balance) = credit_limit::locked_balance(txn, id).await?;
        // Only the part that crosses zero becomes a liability. This includes
        // prepaid sales and sales paid after posting, even with other dues.
        sale.value - balance.max(Decimal::ZERO).min(sale.value)
    } else {
        Decimal::ZERO
    };
    if !restored.is_zero() {
        account_ids.extend([RECEIVABLE_ACCOUNT_ID, CUSTOMER_ADVANCES_ACCOUNT_ID]);
    }
    account_ids.sort_unstable();
    account_ids.dedup();
    for account_id in account_ids {
        if !lock_row_no_key(
            txn,
            "SELECT account_id FROM ledger_accounts WHERE account_id = $1 FOR NO KEY UPDATE",
            account_id,
            "lock ledger account for sale void",
        )
        .await?
        {
            return Err(StatusCode::CONFLICT);
        }
    }

    // 6. Lock the closure summary last (if any) and validate it before writing.
    let summary_ids = txn
        .query_all(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT id FROM batch_closure_summary WHERE batch_id = $1 ORDER BY id FOR NO KEY UPDATE",
            vec![sale.batch_id.into()],
        ))
        .await
        .map_err(internal_error("lock batch closure summary for void"))?;
    if summary_ids.len() > 1 {
        return Err(StatusCode::CONFLICT);
    }
    let summary = if let Some(row) = summary_ids.first() {
        let summary_id: i32 = row
            .try_get("", "id")
            .map_err(internal_error("decode batch closure summary id"))?;
        Some(
            batch_closure_summary::Entity::find_by_id(summary_id)
                .one(txn)
                .await
                .map_err(internal_error("fetch locked batch closure summary"))?
                .ok_or(StatusCode::CONFLICT)?,
        )
    } else {
        None
    };

    if summary.as_ref().is_some_and(|row| row.revenue < sale.value) {
        return Err(StatusCode::CONFLICT);
    }
    // The opening reconciliation already includes pre-ledger sales. Never
    // manufacture a stock adjustment for a sale without a movement.
    reverse_if_ledgered(
        txn,
        batch_id,
        "batch_sales",
        sale_id,
        Some(actor_id),
        Utc::now().date_naive(),
        format!("Void of sale #{sale_id}: {reason}"),
    )
    .await
    .map_err(|e| bird_error_status(&e))?;

    // 7. Append the immutable void record.
    let voided_at: chrono::DateTime<chrono::FixedOffset> = Utc::now().into();
    let txn_group_id = Uuid::new_v4();
    let void = batch_sale_voids::ActiveModel {
        sale_id: Set(sale_id),
        reason: Set(reason.to_string()),
        voided_by: Set(actor_id),
        voided_at: Set(voided_at),
        txn_group_id: Set(txn_group_id),
        ..Default::default()
    }
    .insert(txn)
    .await
    .map_err(internal_error("insert batch sale void"))?;

    // 8. Append inverse journal postings for the actual original accounts and
    // amounts, and apply the matching balance deltas.
    for leg in &reversal_legs {
        ledger_entries::ActiveModel {
            account_id: Set(leg.account_id),
            debit: Set(leg.debit),
            credit: Set(leg.credit),
            txn_date: Set(voided_at.date_naive()),
            reference_table: Set(Some("batch_sale_voids".to_string())),
            reference_id: Set(Some(void.void_id)),
            narration: Set(Some(format!(
                "Void of sale #{} (batch {}): {}",
                sale_id, sale.batch_id, reason
            ))),
            txn_group_id: Set(txn_group_id),
            created_at: Set(voided_at),
            created_by: Set(Some(actor_id)),
            ..Default::default()
        }
        .insert(txn)
        .await
        .map_err(internal_error("insert inverse ledger entry for sale void"))?;

        update_account_balance(
            txn,
            leg.account_id,
            Some(leg.amount()),
            leg.balance_is_debit(),
        )
        .await?;
    }

    post_advance_transfer(
        txn,
        restored,
        void.void_id,
        txn_group_id,
        voided_at.date_naive(),
        actor_id,
        true,
    )
    .await?;

    // 9. Reverse the linked debt exactly once.
    match origin {
        VoidOrigin::Order(order) => {
            let order_id = order.order_id;
            let mut active: orders::ActiveModel = order.into();
            active.status = Set(OrderStatus::Reversed);
            active
                .update(txn)
                .await
                .map_err(internal_error("mark order reversed for sale void"))?;

            audit_log::ActiveModel {
                order_id: Set(order_id),
                actor_type: Set("admin".to_string()),
                actor_id: Set(actor_id),
                action: Set("sale_voided".to_string()),
                field_changed: Set(Some("status".to_string())),
                old_value: Set(Some("CONFIRMED".to_string())),
                new_value: Set(Some(order_status_str(OrderStatus::Reversed))),
                ..Default::default()
            }
            .insert(txn)
            .await
            .map_err(internal_error("audit order reversal for sale void"))?;
        }
        VoidOrigin::DirectAppDebit {
            app_trader_id,
            amount,
        } => {
            trader_ledger_entries::ActiveModel {
                trader_id: Set(app_trader_id),
                order_id: Set(None),
                batch_sale_id: Set(Some(sale_id)),
                entry_type: Set(LedgerEntryType::Reversal),
                amount: Set(amount),
                payment_mode: Set(None),
                screenshot_url: Set(None),
                ..Default::default()
            }
            .insert(txn)
            .await
            .map_err(internal_error("insert manual app debit reversal"))?;
        }
        // No app-ledger debit was created for these sales; payments stay and
        // become available credit.
        VoidOrigin::DirectAppNoDebit | VoidOrigin::DirectLegacy => {}
    }

    // 10. Restore stock and recompute batch revenue/profit once.
    if let Some(summary) = summary {
        let total_expenses = compute_total_expenses(txn, sale.batch_id)
            .await
            .map_err(internal_error("compute batch expenses for sale void"))?;
        let new_revenue = summary.revenue - sale.value;
        let mut active: batch_closure_summary::ActiveModel = summary.into();
        active.revenue = Set(new_revenue);
        active.gross_profit = Set(new_revenue - total_expenses);
        active
            .update(txn)
            .await
            .map_err(internal_error("update batch closure summary for sale void"))?;
    }

    Ok(void)
}

/// POST /admin/batch_sales/{id}/void
pub async fn void_batch_sale(
    State(db): State<DatabaseConnection>,
    Path(sale_id): Path<i32>,
    Extension(sub): Extension<String>,
    Extension(role): Extension<UserRole>,
    Json(payload): Json<VoidBatchSalePayload>,
) -> Result<Json<batch_sale_voids::Model>, StatusCode> {
    // Authorization and validation happen before any database access.
    let actor_id = authorize_void(&role, &sub)?;
    let reason = validate_void_reason(&payload.reason)?;

    let txn = db
        .begin()
        .await
        .map_err(internal_error("begin void transaction"))?;

    match void_batch_sale_in_txn(&txn, sale_id, actor_id, &reason).await {
        Ok(void) => {
            txn.commit()
                .await
                .map_err(internal_error("commit void transaction"))?;
            Ok(Json(void))
        }
        Err(status) => {
            let _ = txn.rollback().await;
            Err(status)
        }
    }
}

/// GET /getall/batch_sale_voids?batch_id=
pub async fn get_batch_sale_voids_handler(
    State(db): State<DatabaseConnection>,
    Query(params): Query<BatchSaleVoidQuery>,
    Extension(role): Extension<UserRole>,
) -> Result<Json<Vec<BatchSaleVoidView>>, StatusCode> {
    authorize_void_history(&role)?;

    let sql = r#"
        SELECT
            v.void_id,
            v.sale_id,
            s.batch_id,
            s.item_code,
            s.trader_id,
            s.app_trader_id,
            s.avg_weight,
            s.rate,
            s.quantity,
            s.value,
            CAST(s.payment_type AS TEXT) AS payment_type,
            s.sale_date,
            s.order_id,
            v.reason,
            v.voided_by,
            u.name AS voided_by_name,
            v.voided_at,
            v.txn_group_id
        FROM batch_sale_voids v
        JOIN batch_sales s ON s.id = v.sale_id
        LEFT JOIN users u ON u.user_id = v.voided_by
        WHERE ($1::integer IS NULL OR s.batch_id = $1)
        ORDER BY v.voided_at DESC, v.void_id DESC
    "#;

    let result = batch_sale_voids::Entity::find()
        .from_raw_sql(Statement::from_sql_and_values(
            DbBackend::Postgres,
            sql,
            vec![params.batch_id.into()],
        ))
        .into_model::<BatchSaleVoidView>()
        .all(&db)
        .await
        .map_err(internal_error("fetch batch sale void history"))?;

    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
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

    fn sale_entry(
        account_id: i32,
        debit: Option<Decimal>,
        credit: Option<Decimal>,
        group: Uuid,
    ) -> ledger_entries::Model {
        ledger_entries::Model {
            entry_id: 1,
            account_id,
            debit,
            credit,
            txn_date: Utc::now().date_naive(),
            reference_table: Some("batch_sales".to_string()),
            reference_id: Some(7),
            narration: None,
            txn_group_id: group,
            created_at: Utc::now().into(),
            created_by: Some(1),
        }
    }

    #[test]
    fn only_admin_with_numeric_subject_can_void() {
        assert_eq!(authorize_void(&UserRole::Admin, "42"), Ok(42));
        for role in [UserRole::Supervisor, UserRole::Accountant, UserRole::Trader] {
            assert_eq!(
                authorize_void(&role, "42"),
                Err(StatusCode::FORBIDDEN),
                "role {role:?} must not void"
            );
        }
        assert_eq!(
            authorize_void(&UserRole::Admin, "not-a-user-id"),
            Err(StatusCode::UNAUTHORIZED)
        );
    }

    #[test]
    fn void_reason_must_be_nonblank_and_is_trimmed() {
        assert_eq!(validate_void_reason("   "), Err(StatusCode::BAD_REQUEST));
        assert_eq!(validate_void_reason(""), Err(StatusCode::BAD_REQUEST));
        assert_eq!(
            validate_void_reason("  keyed twice  "),
            Ok("keyed twice".to_string())
        );
    }

    #[test]
    fn void_history_is_admin_only() {
        assert_eq!(authorize_void_history(&UserRole::Admin), Ok(()));
        for role in [UserRole::Supervisor, UserRole::Accountant, UserRole::Trader] {
            assert_eq!(authorize_void_history(&role), Err(StatusCode::FORBIDDEN));
        }
    }

    #[tokio::test]
    async fn non_admin_void_is_rejected_before_database_access() {
        let db = unreachable_lazy_db().await;
        let result = void_batch_sale(
            State(db),
            Path(7),
            Extension("9".to_string()),
            Extension(UserRole::Supervisor),
            Json(VoidBatchSalePayload {
                reason: "valid reason".to_string(),
            }),
        )
        .await;
        assert!(matches!(result, Err(StatusCode::FORBIDDEN)));
    }

    #[tokio::test]
    async fn blank_reason_is_rejected_before_database_access() {
        let db = unreachable_lazy_db().await;
        let result = void_batch_sale(
            State(db),
            Path(7),
            Extension("1".to_string()),
            Extension(UserRole::Admin),
            Json(VoidBatchSalePayload {
                reason: " \t\n ".to_string(),
            }),
        )
        .await;
        assert!(matches!(result, Err(StatusCode::BAD_REQUEST)));
    }

    #[tokio::test]
    async fn admin_with_reason_and_valid_role_reaches_database() {
        let db = unreachable_lazy_db().await;
        let result = void_batch_sale(
            State(db),
            Path(7),
            Extension("1".to_string()),
            Extension(UserRole::Admin),
            Json(VoidBatchSalePayload {
                reason: "duplicate entry".to_string(),
            }),
        )
        .await;
        // Authorization/reason validation passed; the unreachable DB rejects the lock.
        assert!(matches!(result, Err(StatusCode::INTERNAL_SERVER_ERROR)));
    }

    #[tokio::test]
    async fn non_admin_void_history_is_rejected_before_database_access() {
        let db = unreachable_lazy_db().await;
        let result = get_batch_sale_voids_handler(
            State(db),
            Query(BatchSaleVoidQuery { batch_id: None }),
            Extension(UserRole::Accountant),
        )
        .await;
        assert!(matches!(result, Err(StatusCode::FORBIDDEN)));
    }

    #[test]
    fn reversal_plan_swaps_actual_accounts_and_amounts() {
        let group = Uuid::new_v4();
        let value = Decimal::from(500);
        let entries = vec![
            sale_entry(110, Some(value), None, group),
            sale_entry(108, None, Some(value), group),
        ];

        let legs = plan_ledger_reversal(&entries, value).expect("valid journal");
        assert_eq!(legs.len(), 2);
        assert_eq!(legs[0].account_id, 110);
        assert_eq!(legs[0].debit, None);
        assert_eq!(legs[0].credit, Some(value));
        assert!(!legs[0].balance_is_debit());
        assert_eq!(legs[1].account_id, 108);
        assert_eq!(legs[1].debit, Some(value));
        assert_eq!(legs[1].credit, None);
        assert!(legs[1].balance_is_debit());
    }

    #[test]
    fn reversal_plan_uses_nonstandard_original_accounts() {
        let group = Uuid::new_v4();
        let value = Decimal::from(125);
        let entries = vec![
            sale_entry(101, Some(value), None, group),
            sale_entry(999, None, Some(value), group),
        ];
        let legs = plan_ledger_reversal(&entries, value).expect("valid journal");
        assert_eq!(legs[0].account_id, 101);
        assert_eq!(legs[1].account_id, 999);
    }

    #[test]
    fn reversal_plan_fails_closed_on_bad_postings() {
        let group = Uuid::new_v4();
        let other_group = Uuid::new_v4();
        let value = Decimal::from(500);

        // Missing journal.
        assert_eq!(plan_ledger_reversal(&[], value), Err(StatusCode::CONFLICT));
        // Unbalanced.
        let unbalanced = vec![
            sale_entry(110, Some(value), None, group),
            sale_entry(108, None, Some(Decimal::from(499)), group),
        ];
        assert_eq!(
            plan_ledger_reversal(&unbalanced, value),
            Err(StatusCode::CONFLICT)
        );
        // Sale value differs from posted amount.
        let valid = vec![
            sale_entry(110, Some(value), None, group),
            sale_entry(108, None, Some(value), group),
        ];
        assert_eq!(
            plan_ledger_reversal(&valid, Decimal::from(501)),
            Err(StatusCode::CONFLICT)
        );
        // Multiple transaction groups.
        let split_group = vec![
            sale_entry(110, Some(value), None, group),
            sale_entry(108, None, Some(value), other_group),
        ];
        assert_eq!(
            plan_ledger_reversal(&split_group, value),
            Err(StatusCode::CONFLICT)
        );
        // Both sides or negative amount.
        let both_sides = vec![
            sale_entry(110, Some(value), Some(value), group),
            sale_entry(108, None, Some(value), group),
        ];
        assert_eq!(
            plan_ledger_reversal(&both_sides, value),
            Err(StatusCode::CONFLICT)
        );
        let negative = vec![
            sale_entry(110, Some(-value), None, group),
            sale_entry(108, None, Some(-value), group),
        ];
        assert_eq!(
            plan_ledger_reversal(&negative, value),
            Err(StatusCode::CONFLICT)
        );
        // Missing credit leg.
        let missing_credit = vec![sale_entry(110, Some(value), None, group)];
        assert_eq!(
            plan_ledger_reversal(&missing_credit, value),
            Err(StatusCode::CONFLICT)
        );
        // Missing debit leg.
        let missing_debit = vec![sale_entry(108, None, Some(value), group)];
        assert_eq!(
            plan_ledger_reversal(&missing_debit, value),
            Err(StatusCode::CONFLICT)
        );
        // Same account on both sides.
        let same_account = vec![
            sale_entry(110, Some(value), None, group),
            sale_entry(110, None, Some(value), group),
        ];
        assert_eq!(
            plan_ledger_reversal(&same_account, value),
            Err(StatusCode::CONFLICT)
        );
        // Extra/incomplete zero-value journal.
        let zero_value = Decimal::ZERO;
        let zero_entries = vec![
            sale_entry(110, Some(zero_value), None, group),
            sale_entry(108, None, Some(zero_value), group),
        ];
        assert_eq!(
            plan_ledger_reversal(&zero_entries, zero_value),
            Err(StatusCode::CONFLICT)
        );
        // Extra legs are rejected even when both sides exist.
        let extra_leg = vec![
            sale_entry(110, Some(value), None, group),
            sale_entry(108, None, Some(value), group),
            sale_entry(101, Some(Decimal::ZERO), None, group),
        ];
        assert_eq!(
            plan_ledger_reversal(&extra_leg, value),
            Err(StatusCode::CONFLICT)
        );
    }

    #[test]
    fn reversal_quantity_must_be_whole_and_positive() {
        assert_eq!(whole_positive_i32(Decimal::from(12)), Ok(12));
        assert_eq!(
            whole_positive_i32(Decimal::from(0)),
            Err(StatusCode::CONFLICT)
        );
        assert_eq!(
            whole_positive_i32(Decimal::try_from(1.5).unwrap()),
            Err(StatusCode::CONFLICT)
        );
    }
}
