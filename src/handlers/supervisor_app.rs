use crate::handlers::bird_ledger::{
    apply_bird_movement, BirdLedgerError, BirdMovementInput, BirdMovementKind,
};
use std::collections::HashMap;

use super::credit_limit::{self, Approval, Exception};
use crate::consts::{has_at_most_two_decimals, round_money};
use crate::handlers::batch_sales::{insert_batch_sales_ledger_entries, update_batch_financials};
use crate::handlers::order_transitions::{
    ensure_order_status, lock_order_for_transition, update_order_conditionally, BatchTransitionLock,
};
use crate::handlers::trader_app::{
    build_order_response, build_order_responses, order_status_str, parse_order_status,
};
use crate::models::{
    AppTraderView, ClearWeightQuery, CloseOrderPayload, OrderResponse, PaginatedOrderResponses,
    RejectOrderPayload, SupervisorBatchResponse, SupervisorOrderQuery, SupervisorOrdersPageQuery,
    TraderOrderQuery, WeightPayload,
};
use axum::{
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    Json,
};
use chrono::Utc;
use entity::sea_orm_active_enums::{BatchStatus, OrderStatus, PaymentType, UserRole};
use entity::{app_traders, audit_log, batch_sales, batches, farms, orders};
use sea_orm::prelude::Decimal;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection, DatabaseTransaction,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set, TransactionTrait,
};

fn parse_batch_status(raw: &str) -> Option<BatchStatus> {
    match raw.to_lowercase().as_str() {
        "open" => Some(BatchStatus::Open),
        "live" => Some(BatchStatus::Live),
        "closed" => Some(BatchStatus::Closed),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClearWeightDecision {
    ResetToPending,
    ExpireClosed,
    ConfirmExpiry,
}

/// Decides what clearing a WEIGHT_ENTERED order does. A closed batch can only
/// clear to EXPIRED after explicit acknowledgement, never back to PENDING.
pub(crate) fn clear_weight_decision(
    batch_status: Option<&BatchStatus>,
    confirm_expired: bool,
) -> ClearWeightDecision {
    if batch_status == Some(&BatchStatus::Closed) {
        if confirm_expired {
            ClearWeightDecision::ExpireClosed
        } else {
            ClearWeightDecision::ConfirmExpiry
        }
    } else {
        ClearWeightDecision::ResetToPending
    }
}

fn supervisor_id_from_sub(sub: &str) -> Result<i32, StatusCode> {
    sub.parse::<i32>().map_err(|_| StatusCode::UNAUTHORIZED)
}

async fn write_audit<C: ConnectionTrait>(
    txn: &C,
    order_id: i32,
    (actor_id, actor_type): (i32, &str),
    action: &str,
    field: Option<&str>,
    old: Option<&str>,
    new: Option<&str>,
) -> Result<(), StatusCode> {
    let row = audit_log::ActiveModel {
        order_id: Set(order_id),
        actor_type: Set(actor_type.to_string()),
        actor_id: Set(actor_id),
        action: Set(action.to_string()),
        field_changed: Set(field.map(String::from)),
        old_value: Set(old.map(String::from)),
        new_value: Set(new.map(String::from)),
        ..Default::default()
    };
    row.insert(txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(())
}

/// GET /supervisor/batches?status=
pub async fn supervisor_batches_handler(
    State(db): State<DatabaseConnection>,
    Query(params): Query<TraderOrderQuery>,
) -> Result<Json<Vec<SupervisorBatchResponse>>, StatusCode> {
    let mut query = batches::Entity::find();
    if let Some(raw) = params.status {
        let status = parse_batch_status(&raw).ok_or(StatusCode::BAD_REQUEST)?;
        query = query.filter(batches::Column::Status.eq(status));
    }

    let batch_list = query
        .order_by_desc(batches::Column::CreatedAt)
        .all(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let farm_ids: Vec<i32> = batch_list.iter().filter_map(|b| b.farm_id).collect();
    let farms_map: HashMap<i32, farms::Model> = if farm_ids.is_empty() {
        HashMap::new()
    } else {
        farms::Entity::find()
            .filter(farms::Column::FarmId.is_in(farm_ids))
            .all(&db)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
            .into_iter()
            .map(|f| (f.farm_id, f))
            .collect()
    };

    let batch_ids: Vec<i32> = batch_list.iter().map(|b| b.batch_id).collect();
    let mut pending_count: HashMap<i32, i32> = HashMap::new();
    if !batch_ids.is_empty() {
        let pending = orders::Entity::find()
            .filter(orders::Column::BatchId.is_in(batch_ids))
            .filter(orders::Column::Status.eq(OrderStatus::Pending))
            .all(&db)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        for o in pending {
            *pending_count.entry(o.batch_id).or_insert(0) += 1;
        }
    }

    let out = batch_list
        .into_iter()
        .filter_map(|b| {
            let farm = b.farm_id.and_then(|fid| farms_map.get(&fid)).cloned();
            if let Some(farm) = farm {
                Some(SupervisorBatchResponse {
                    batch_id: b.batch_id,
                    status: b.status,
                    avg_body_weight: b.avg_body_weight,
                    activated_at: b.activated_at,
                    closed_at: b.closed_at,
                    farm: farm.into(),
                    pending_orders: pending_count.get(&b.batch_id).copied().unwrap_or(0),
                })
            } else {
                None
            }
        })
        .collect();

    Ok(Json(out))
}

/// GET /supervisor/batches/{id}/pending-orders
pub async fn pending_orders_handler(
    State(db): State<DatabaseConnection>,
    Path(batch_id): Path<i32>,
) -> Result<Json<Vec<OrderResponse>>, StatusCode> {
    batches::Entity::find_by_id(batch_id)
        .one(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;

    let orders_list = orders::Entity::find()
        .filter(orders::Column::BatchId.eq(batch_id))
        .filter(orders::Column::Status.eq(OrderStatus::Pending))
        .order_by_asc(orders::Column::CreatedAt)
        .all(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(build_order_responses(&db, orders_list).await?))
}

async fn enter_weight_in_txn(
    txn: &DatabaseTransaction,
    order_id: i32,
    actor_id: i32,
    payload: &WeightPayload,
) -> Result<orders::Model, StatusCode> {
    let locked =
        lock_order_for_transition(txn, order_id, None, BatchTransitionLock::Shared).await?;
    ensure_order_status(&locked.order, &[OrderStatus::Pending])?;
    if locked.batch.status == Some(BatchStatus::Closed) {
        return Err(StatusCode::CONFLICT);
    }

    let changes = orders::ActiveModel {
        actual_weight: Set(Some(payload.actual_weight)),
        actual_birds: Set(Some(payload.actual_birds)),
        status: Set(OrderStatus::WeightEntered),
        weight_entered_at: Set(Some(Utc::now().into())),
        ..Default::default()
    };
    let updated = update_order_conditionally(txn, order_id, OrderStatus::Pending, changes).await?;

    write_audit(
        txn,
        order_id,
        (actor_id, "supervisor"),
        "weight_entered",
        Some("weight"),
        None,
        Some(&payload.actual_weight.to_string()),
    )
    .await?;
    write_audit(
        txn,
        order_id,
        (actor_id, "supervisor"),
        "birds_entered",
        Some("birds"),
        None,
        Some(&payload.actual_birds.to_string()),
    )
    .await?;

    Ok(updated)
}

/// PATCH /supervisor/orders/{id}/weight
pub async fn enter_weight_handler(
    State(db): State<DatabaseConnection>,
    Path(order_id): Path<i32>,
    Extension(sub): Extension<String>,
    Json(payload): Json<WeightPayload>,
) -> Result<Json<OrderResponse>, StatusCode> {
    let actor_id = supervisor_id_from_sub(&sub)?;
    if payload.actual_weight <= Decimal::ZERO
        || payload.actual_birds <= 0
        || !has_at_most_two_decimals(payload.actual_weight)
    {
        return Err(StatusCode::BAD_REQUEST);
    }

    let txn = db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let updated = match enter_weight_in_txn(&txn, order_id, actor_id, &payload).await {
        Ok(order) => order,
        Err(status) => {
            let _ = txn.rollback().await;
            return Err(status);
        }
    };

    txn.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    build_order_response(&db, updated).await
}

async fn clear_weight_in_txn(
    txn: &DatabaseTransaction,
    order_id: i32,
    actor_id: i32,
    confirm_expired: bool,
) -> Result<orders::Model, StatusCode> {
    let locked =
        lock_order_for_transition(txn, order_id, None, BatchTransitionLock::Shared).await?;
    ensure_order_status(&locked.order, &[OrderStatus::WeightEntered])?;

    let decision = clear_weight_decision(locked.batch.status.as_ref(), confirm_expired);
    if decision == ClearWeightDecision::ConfirmExpiry {
        return Err(StatusCode::CONFLICT);
    }
    let expiring = decision == ClearWeightDecision::ExpireClosed;

    let old_weight = locked.order.actual_weight.map(|w| w.to_string());
    let mut changes = orders::ActiveModel {
        actual_weight: Set(None),
        actual_birds: Set(None),
        status: Set(if expiring {
            OrderStatus::Expired
        } else {
            OrderStatus::Pending
        }),
        weight_entered_at: Set(None),
        ..Default::default()
    };
    if expiring {
        changes.expired_at = Set(Some(Utc::now().into()));
    }
    let updated =
        update_order_conditionally(txn, order_id, OrderStatus::WeightEntered, changes).await?;

    write_audit(
        txn,
        order_id,
        (actor_id, "supervisor"),
        "weight_cleared",
        Some("weight"),
        old_weight.as_deref(),
        None,
    )
    .await?;
    let old_birds = locked.order.actual_birds.map(|n| n.to_string());
    write_audit(
        txn,
        order_id,
        (actor_id, "supervisor"),
        "birds_cleared",
        Some("actual_birds"),
        old_birds.as_deref(),
        None,
    )
    .await?;
    if expiring {
        write_audit(
            txn,
            order_id,
            (actor_id, "supervisor"),
            "status_change",
            Some("status"),
            Some(&order_status_str(OrderStatus::WeightEntered)),
            Some(&order_status_str(OrderStatus::Expired)),
        )
        .await?;
    }

    Ok(updated)
}

/// DELETE /supervisor/orders/{id}/weight?confirm_expired=true
pub async fn clear_weight_handler(
    State(db): State<DatabaseConnection>,
    Path(order_id): Path<i32>,
    Extension(sub): Extension<String>,
    Query(params): Query<ClearWeightQuery>,
) -> Result<Json<OrderResponse>, StatusCode> {
    let actor_id = supervisor_id_from_sub(&sub)?;

    let txn = db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let updated = match clear_weight_in_txn(&txn, order_id, actor_id, params.confirm_expired).await
    {
        Ok(order) => order,
        Err(status) => {
            let _ = txn.rollback().await;
            return Err(status);
        }
    };

    txn.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    build_order_response(&db, updated).await
}

/// GET /supervisor/orders/confirm-queue
pub async fn confirm_queue_handler(
    State(db): State<DatabaseConnection>,
) -> Result<Json<Vec<OrderResponse>>, StatusCode> {
    let orders_list = orders::Entity::find()
        .filter(orders::Column::Status.eq(OrderStatus::WeightEntered))
        .order_by_asc(orders::Column::CreatedAt)
        .all(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(build_order_responses(&db, orders_list).await?))
}

async fn close_order_in_txn(
    txn: &DatabaseTransaction,
    order_id: i32,
    actor: (i32, &str),
    payload: &CloseOrderPayload,
    approval: Option<Exception>,
) -> Result<orders::Model, StatusCode> {
    // Close touches batch-level financial totals, so it holds the batch row
    // exclusively; the batch is always locked before the order.
    let locked =
        lock_order_for_transition(txn, order_id, None, BatchTransitionLock::Exclusive).await?;
    let order = locked.order;
    ensure_order_status(&order, &[OrderStatus::WeightEntered])?;
    let actor_id = actor.0;
    // A clear and re-entry can leave the same status with different measurements.
    let (Some(weight), Some(birds)) = (order.actual_weight, order.actual_birds) else {
        return Err(StatusCode::CONFLICT);
    };
    // Older clients send only final values. Treat those as their reviewed
    // baseline so they can confirm an unchanged order but never correct it.
    let expected = match (payload.expected_weight, payload.expected_birds) {
        (Some(kg), Some(count)) => (kg, count),
        (None, None) => (payload.actual_weight, payload.actual_birds),
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    if (weight, birds) != expected {
        return Err(StatusCode::CONFLICT);
    }
    let correction = if weight != payload.actual_weight || birds != payload.actual_birds {
        let reason = payload
            .correction_reason
            .as_deref()
            .unwrap_or_default()
            .trim();
        if !(1..=500).contains(&reason.chars().count()) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Some(reason)
    } else {
        None
    };

    // Money is stored with 2-decimal precision in orders, receipts, journals and
    // account balances; round once and reuse the same amount everywhere.
    let total_amount = round_money(
        payload
            .actual_weight
            .checked_mul(payload.entry_rate)
            .ok_or(StatusCode::BAD_REQUEST)?,
    );
    if total_amount <= Decimal::ZERO {
        return Err(StatusCode::BAD_REQUEST);
    }

    let (app_trader, advance_applied) =
        credit_limit::check(txn, order.trader_id, total_amount, approval.as_ref()).await?;
    let changes = orders::ActiveModel {
        actual_weight: Set(Some(payload.actual_weight)),
        actual_birds: Set(Some(payload.actual_birds)),
        entry_rate: Set(Some(payload.entry_rate)),
        total_amount: Set(Some(total_amount)),
        status: Set(OrderStatus::Confirmed),
        confirmed_at: Set(Some(Utc::now().into())),
        ..Default::default()
    };
    let updated =
        update_order_conditionally(txn, order_id, OrderStatus::WeightEntered, changes).await?;

    write_audit(
        txn,
        order_id,
        actor,
        "rate_set",
        Some("entry_rate"),
        None,
        Some(&payload.entry_rate.to_string()),
    )
    .await?;
    write_audit(
        txn,
        order_id,
        actor,
        "order_closed",
        Some("status"),
        Some(&order_status_str(OrderStatus::WeightEntered)),
        Some(&order_status_str(OrderStatus::Confirmed)),
    )
    .await?;
    if let Some(reason) = correction {
        let measurements =
            |kg: Decimal, count: i32| format!("{} kg, {count} birds", kg.normalize());
        write_audit(
            txn,
            order_id,
            actor,
            "measurements_corrected",
            Some("measurements"),
            Some(&measurements(weight, birds)),
            Some(&measurements(payload.actual_weight, payload.actual_birds)),
        )
        .await?;
        write_audit(
            txn,
            order_id,
            actor,
            "correction_reason",
            Some("reason"),
            None,
            Some(reason),
        )
        .await?;
    }

    // Append a row to batch_sales for this closed order. Every supervisor close
    // is a credit sale: Dr receivable 110 / Cr revenue 108, never cash.
    let legacy_trader_id = app_trader.linked_trader_id.ok_or(StatusCode::BAD_REQUEST)?;

    let new_sale = batch_sales::ActiveModel {
        item_code: Set("DC101".to_string()),
        batch_id: Set(order.batch_id),
        trader_id: Set(legacy_trader_id),
        app_trader_id: Set(Some(order.trader_id)),
        order_id: Set(Some(order_id)),
        sale_origin: Set(Some("ORDER".to_string())),
        // Legacy column name: manual sales, FCR and reports use total kilograms.
        avg_weight: Set(payload.actual_weight),
        rate: Set(payload.entry_rate),
        quantity: Set(Decimal::from(payload.actual_birds)),
        value: Set(total_amount),
        payment_type: Set(PaymentType::Receivable),
        sale_date: Set(Utc::now().date_naive()),
        ..Default::default()
    };

    let inserted_sale = new_sale
        .insert(txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    if let Some(approval) = approval {
        approval.record(txn, &inserted_sale, actor_id).await?;
    }
    // Deduct live birds through the same ledger path used by direct web sales.
    if let Err(e) = apply_bird_movement(
        txn,
        BirdMovementInput {
            batch_id: order.batch_id,
            kind: BirdMovementKind::Sale,
            delta: -payload.actual_birds,
            movement_date: Utc::now().date_naive(),
            actor_id: Some(actor_id),
            source_table: "batch_sales",
            source_id: inserted_sale.id,
            reverses_movement_id: None,
            notes: format!(
                "Supervisor close of order #{}: {} birds (sale #{})",
                order.order_id, payload.actual_birds, inserted_sale.id
            ),
        },
    )
    .await
    {
        return Err(match e {
            BirdLedgerError::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
            BirdLedgerError::InsufficientStock { .. }
            | BirdLedgerError::Unreconciled(_)
            | BirdLedgerError::DuplicateSource { .. }
            | BirdLedgerError::AlreadyReversed { .. } => StatusCode::CONFLICT,
            _ => StatusCode::BAD_REQUEST,
        });
    }

    // Reuse the batch-sale helper: posts Dr 110 / Cr 108 and updates balances.
    // The trader's due is derived once from this CONFIRMED order; do not insert
    // a manual trader_ledger_entries debit here or it would double-charge.
    insert_batch_sales_ledger_entries(txn, &inserted_sale, actor_id, advance_applied)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    update_batch_financials(txn, order.batch_id, total_amount)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(updated)
}

/// PATCH /supervisor/orders/{id}/close
pub async fn close_order_handler(
    State(db): State<DatabaseConnection>,
    Path(order_id): Path<i32>,
    Extension(sub): Extension<String>,
    Extension(role): Extension<UserRole>,
    Json(payload): Json<CloseOrderPayload>,
) -> Result<Json<OrderResponse>, StatusCode> {
    close(db, order_id, sub, role, payload, None).await
}

pub async fn approve_close(
    State(db): State<DatabaseConnection>,
    Path(order_id): Path<i32>,
    Extension(sub): Extension<String>,
    Extension(role): Extension<UserRole>,
    Json(request): Json<Approval<CloseOrderPayload>>,
) -> Result<Json<OrderResponse>, StatusCode> {
    if role != UserRole::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    let (sale, approval) = request.split()?;
    close(db, order_id, sub, role, sale, Some(approval)).await
}

async fn close(
    db: DatabaseConnection,
    order_id: i32,
    sub: String,
    role: UserRole,
    payload: CloseOrderPayload,
    approval: Option<Exception>,
) -> Result<Json<OrderResponse>, StatusCode> {
    let actor_id = supervisor_id_from_sub(&sub)?;
    let actor_type = match role {
        UserRole::Admin => "admin",
        UserRole::Supervisor => "supervisor",
        _ => return Err(StatusCode::FORBIDDEN),
    };
    if payload.actual_weight <= Decimal::ZERO
        || payload.actual_birds <= 0
        || payload.entry_rate < Decimal::ZERO
        || !has_at_most_two_decimals(payload.actual_weight)
        || !has_at_most_two_decimals(payload.entry_rate)
    {
        return Err(StatusCode::BAD_REQUEST);
    }

    let txn = db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let updated = match close_order_in_txn(
        &txn,
        order_id,
        (actor_id, actor_type),
        &payload,
        approval,
    )
    .await
    {
        Ok(order) => order,
        Err(status) => {
            let _ = txn.rollback().await;
            return Err(status);
        }
    };

    txn.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    build_order_response(&db, updated).await
}

async fn reject_order_in_txn(
    txn: &DatabaseTransaction,
    order_id: i32,
    actor_id: i32,
    payload: &RejectOrderPayload,
) -> Result<orders::Model, StatusCode> {
    let locked =
        lock_order_for_transition(txn, order_id, None, BatchTransitionLock::Shared).await?;
    let order = locked.order;
    ensure_order_status(&order, &[OrderStatus::Pending, OrderStatus::WeightEntered])?;

    let old_status = order_status_str(order.status.clone());
    let previous_status = order.status.clone();
    let changes = orders::ActiveModel {
        status: Set(OrderStatus::RejectedBySupervisor),
        rejected_at: Set(Some(Utc::now().into())),
        rejection_reason: Set(Some(payload.reason.clone())),
        ..Default::default()
    };
    let updated = update_order_conditionally(txn, order_id, previous_status, changes).await?;

    write_audit(
        txn,
        order_id,
        (actor_id, "supervisor"),
        "order_rejected",
        Some("status"),
        Some(&old_status),
        Some(&order_status_str(OrderStatus::RejectedBySupervisor)),
    )
    .await?;

    Ok(updated)
}

/// POST /supervisor/orders/{id}/reject
pub async fn reject_order_handler(
    State(db): State<DatabaseConnection>,
    Path(order_id): Path<i32>,
    Extension(sub): Extension<String>,
    Json(payload): Json<RejectOrderPayload>,
) -> Result<Json<OrderResponse>, StatusCode> {
    let actor_id = supervisor_id_from_sub(&sub)?;
    if payload.reason.trim().is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }

    let txn = db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let updated = match reject_order_in_txn(&txn, order_id, actor_id, &payload).await {
        Ok(order) => order,
        Err(status) => {
            let _ = txn.rollback().await;
            return Err(status);
        }
    };

    txn.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    build_order_response(&db, updated).await
}

/// GET /supervisor/orders?batch_id=&status=
pub async fn all_orders_handler(
    State(db): State<DatabaseConnection>,
    Query(params): Query<SupervisorOrderQuery>,
) -> Result<Json<Vec<OrderResponse>>, StatusCode> {
    let mut query = orders::Entity::find();

    if let Some(batch_id) = params.batch_id {
        query = query.filter(orders::Column::BatchId.eq(batch_id));
    }

    if let Some(raw) = params.status {
        let status = parse_order_status(&raw).ok_or(StatusCode::BAD_REQUEST)?;
        query = query.filter(orders::Column::Status.eq(status));
    }

    let orders_list = query
        .order_by_desc(orders::Column::CreatedAt)
        .all(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(build_order_responses(&db, orders_list).await?))
}

/// GET /supervisor/orders/paginated?page=&page_size=&batch_id=&status=
pub async fn supervisor_orders_paginated_handler(
    State(db): State<DatabaseConnection>,
    Query(params): Query<SupervisorOrdersPageQuery>,
) -> Result<Json<PaginatedOrderResponses>, StatusCode> {
    let page_size = params.page_size.unwrap_or(25).clamp(1, 200);
    let page = params.page.unwrap_or(1).max(1);

    let mut query = orders::Entity::find();

    if let Some(batch_id) = params.batch_id {
        query = query.filter(orders::Column::BatchId.eq(batch_id));
    }

    if let Some(raw) = params.status {
        let status = parse_order_status(&raw).ok_or(StatusCode::BAD_REQUEST)?;
        query = query.filter(orders::Column::Status.eq(status));
    }

    let query = query.order_by_desc(orders::Column::CreatedAt);

    let paginator = query.paginate(&db, page_size);
    let total_count = paginator
        .num_items()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let orders_list = paginator
        .fetch_page(page - 1)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let total_pages = if total_count == 0 {
        0
    } else {
        (total_count + page_size - 1) / page_size
    };

    Ok(Json(PaginatedOrderResponses {
        items: build_order_responses(&db, orders_list).await?,
        page,
        page_size,
        total_count,
        total_pages,
    }))
}

/// GET /supervisor/orders/{id}
pub async fn order_detail_handler(
    State(db): State<DatabaseConnection>,
    Path(order_id): Path<i32>,
) -> Result<Json<OrderResponse>, StatusCode> {
    let order = orders::Entity::find_by_id(order_id)
        .one(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;

    build_order_response(&db, order).await
}

/// GET /supervisor/traders
pub async fn all_app_traders_handler(
    State(db): State<DatabaseConnection>,
) -> Result<Json<Vec<AppTraderView>>, StatusCode> {
    let traders = app_traders::Entity::find()
        .order_by_asc(app_traders::Column::Name)
        .all(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(
        traders
            .into_iter()
            .map(|t| AppTraderView {
                id: t.id,
                name: t.name,
                phone: t.phone,
                email: t.email,
                credit_limit: t.credit_limit,
                credit_terms_days: t.credit_terms_days,
                linked_trader_id: t.linked_trader_id,
            })
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{
        insert_batch, insert_order, insert_reference_rows, test_db,
    };

    async fn audits_for(db: &DatabaseConnection, order_id: i32) -> Vec<audit_log::Model> {
        audit_log::Entity::find()
            .filter(audit_log::Column::OrderId.eq(order_id))
            .order_by_asc(audit_log::Column::AuditId)
            .all(db)
            .await
            .unwrap()
    }

    #[test]
    fn clear_weight_decisions_keep_open_live_pending_and_expire_only_closed() {
        for status in [BatchStatus::Open, BatchStatus::Live] {
            assert_eq!(
                clear_weight_decision(Some(&status), false),
                ClearWeightDecision::ResetToPending
            );
            assert_eq!(
                clear_weight_decision(Some(&status), true),
                ClearWeightDecision::ResetToPending
            );
        }
        assert_eq!(
            clear_weight_decision(Some(&BatchStatus::Closed), false),
            ClearWeightDecision::ConfirmExpiry
        );
        assert_eq!(
            clear_weight_decision(Some(&BatchStatus::Closed), true),
            ClearWeightDecision::ExpireClosed
        );
    }

    #[tokio::test]
    async fn clear_weight_on_closed_batch_without_ack_returns_conflict_without_writes() {
        let db = test_db().await;
        insert_reference_rows(&db).await;
        insert_batch(
            &db,
            1,
            BatchStatus::Closed,
            Some(crate::handlers::test_support::ts()),
        )
        .await;
        insert_order(&db, 10, 1, OrderStatus::WeightEntered).await;

        let result = clear_weight_handler(
            State(db.clone()),
            Path(10),
            Extension("7".to_string()),
            Query(ClearWeightQuery {
                confirm_expired: false,
            }),
        )
        .await;
        assert_eq!(result.map(|_| ()), Err(StatusCode::CONFLICT));

        let order_after = orders::Entity::find_by_id(10)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order_after.status, OrderStatus::WeightEntered);
        assert!(order_after.actual_weight.is_some());
        assert!(order_after.actual_birds.is_some());
        assert!(order_after.weight_entered_at.is_some());
        assert!(order_after.expired_at.is_none());
        assert!(audits_for(&db, 10).await.is_empty());
    }

    #[tokio::test]
    async fn clear_weight_on_closed_batch_with_ack_expires_and_clears_measurements() {
        let db = test_db().await;
        insert_reference_rows(&db).await;
        insert_batch(
            &db,
            1,
            BatchStatus::Closed,
            Some(crate::handlers::test_support::ts()),
        )
        .await;
        insert_order(&db, 10, 1, OrderStatus::WeightEntered).await;

        let response = clear_weight_handler(
            State(db.clone()),
            Path(10),
            Extension("7".to_string()),
            Query(ClearWeightQuery {
                confirm_expired: true,
            }),
        )
        .await
        .expect("acknowledged closed-batch clear should succeed")
        .0;
        assert_eq!(response.status, "EXPIRED");
        assert!(response.actual_weight.is_none());
        assert!(response.actual_birds.is_none());
        assert!(response.weight_entered_at.is_none());
        assert!(response.expired_at.is_some());
        assert_eq!(response.batch_status, Some(BatchStatus::Closed));

        let order_after = orders::Entity::find_by_id(10)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order_after.status, OrderStatus::Expired);
        assert!(order_after.actual_weight.is_none());
        assert!(order_after.actual_birds.is_none());
        assert!(order_after.weight_entered_at.is_none());
        assert!(order_after.expired_at.is_some());

        let audits = audits_for(&db, 10).await;
        assert_eq!(audits.len(), 3);
        assert_eq!(audits[0].action, "weight_cleared");
        assert_eq!(audits[1].action, "birds_cleared");
        assert!(audits[1].old_value.is_some());
        assert_eq!(audits[2].action, "status_change");
        assert_eq!(audits[2].actor_type, "supervisor");
        assert_eq!(audits[2].actor_id, 7);
        assert_eq!(audits[2].field_changed.as_deref(), Some("status"));
        assert_eq!(audits[2].old_value.as_deref(), Some("WEIGHT_ENTERED"));
        assert_eq!(audits[2].new_value.as_deref(), Some("EXPIRED"));
    }

    #[tokio::test]
    async fn clear_weight_on_open_or_live_batch_returns_to_pending() {
        for (idx, status) in [BatchStatus::Open, BatchStatus::Live]
            .into_iter()
            .enumerate()
        {
            let db = test_db().await;
            insert_reference_rows(&db).await;
            let batch_id = idx as i32 + 1;
            let order_id = idx as i32 + 10;
            if batch_id != 1 {
                insert_batch(&db, batch_id, status.clone(), None).await;
            } else {
                insert_batch(&db, 1, status, None).await;
            }
            insert_order(&db, order_id, batch_id, OrderStatus::WeightEntered).await;

            let response = clear_weight_handler(
                State(db.clone()),
                Path(order_id),
                Extension("7".to_string()),
                Query(ClearWeightQuery {
                    confirm_expired: true,
                }),
            )
            .await
            .expect("open/live clear should succeed")
            .0;
            assert_eq!(response.status, "PENDING");
            assert!(response.expired_at.is_none());

            let order_after = orders::Entity::find_by_id(order_id)
                .one(&db)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(order_after.status, OrderStatus::Pending);
            assert!(order_after.actual_weight.is_none());
            assert!(order_after.actual_birds.is_none());
            assert!(order_after.weight_entered_at.is_none());
            assert!(order_after.expired_at.is_none());
            let audits = audits_for(&db, order_id).await;
            assert_eq!(audits.len(), 2);
            assert_eq!(audits[0].action, "weight_cleared");
            assert_eq!(audits[1].action, "birds_cleared");
        }
    }

    #[tokio::test]
    async fn enter_weight_on_closed_batch_is_blocked_without_writes() {
        let db = test_db().await;
        insert_reference_rows(&db).await;
        insert_batch(
            &db,
            1,
            BatchStatus::Closed,
            Some(crate::handlers::test_support::ts()),
        )
        .await;
        insert_order(&db, 10, 1, OrderStatus::Pending).await;

        let result = enter_weight_handler(
            State(db.clone()),
            Path(10),
            Extension("7".to_string()),
            Json(WeightPayload {
                actual_weight: Decimal::from(9),
                actual_birds: 5,
            }),
        )
        .await;
        assert_eq!(result.map(|_| ()), Err(StatusCode::CONFLICT));

        let order_after = orders::Entity::find_by_id(10)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order_after.status, OrderStatus::Pending);
        assert!(order_after.actual_weight.is_none());
        assert!(order_after.weight_entered_at.is_none());
        assert!(audits_for(&db, 10).await.is_empty());
    }

    #[tokio::test]
    async fn reject_after_closure_race_rejects_stale_pending_decision() {
        let db = test_db().await;
        insert_reference_rows(&db).await;
        insert_batch(
            &db,
            1,
            BatchStatus::Closed,
            Some(crate::handlers::test_support::ts()),
        )
        .await;
        insert_order(&db, 10, 1, OrderStatus::Expired).await;

        let result = reject_order_handler(
            State(db.clone()),
            Path(10),
            Extension("7".to_string()),
            Json(RejectOrderPayload {
                reason: "late rejection".to_string(),
            }),
        )
        .await;
        assert_eq!(result.map(|_| ()), Err(StatusCode::CONFLICT));

        let order_after = orders::Entity::find_by_id(10)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order_after.status, OrderStatus::Expired);
        assert!(order_after.rejected_at.is_none());
        assert!(order_after.rejection_reason.is_none());
        assert!(audits_for(&db, 10).await.is_empty());
    }
}
