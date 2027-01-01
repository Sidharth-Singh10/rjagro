//! Shared PostgreSQL locking and conditional transitions for live-selling orders.
//!
//! Lock order is always deterministic:
//!   1. the owning `batches` row (`FOR SHARE` for ordinary order actions,
//!      `FOR UPDATE` for supervisor close and batch closure),
//!   2. the `orders` row (`FOR UPDATE`), then
//!   3. financial rows: atomic balance updates applied in ascending account
//!      id order (no `SELECT FOR UPDATE` on ledger accounts, which would
//!      upgrade FK `KEY SHARE` locks and deadlock), then the batch closure
//!      summary row (`FOR UPDATE`).
//!
//! Booking creation takes the same batch lock first (`FOR SHARE`), preserving
//! its existing serialization with batch closure. Every status change is also
//! written with `WHERE status = <expected>` so a stale writer cannot overwrite
//! a newer state even if a lock is bypassed later.

use axum::http::StatusCode;
use chrono::Utc;
use entity::sea_orm_active_enums::OrderStatus;
use entity::{audit_log, batches, orders};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseTransaction, EntityTrait, QueryFilter, QueryOrder,
    QuerySelect, Set,
};

pub(crate) enum BatchTransitionLock {
    Shared,
    Exclusive,
}

pub(crate) struct LockedOrder {
    pub order: orders::Model,
    pub batch: batches::Model,
}

/// Lock the batch and then the order for a transition, re-reading both under
/// lock. `trader_id` applies ownership filtering to the order lookup (used by
/// trader cancellation) without changing supervisor lookups.
pub(crate) async fn lock_order_for_transition(
    txn: &DatabaseTransaction,
    order_id: i32,
    trader_id: Option<i32>,
    batch_lock: BatchTransitionLock,
) -> Result<LockedOrder, StatusCode> {
    // Read only the immutable batch_id before taking locks. The order is read
    // again with FOR UPDATE below, so this snapshot is never used for status
    // validation or updates.
    let mut lookup = orders::Entity::find().filter(orders::Column::OrderId.eq(order_id));
    if let Some(trader_id) = trader_id {
        lookup = lookup.filter(orders::Column::TraderId.eq(trader_id));
    }
    let snapshot = lookup
        .one(txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;

    let batch_query = batches::Entity::find_by_id(snapshot.batch_id);
    let batch = match batch_lock {
        BatchTransitionLock::Shared => batch_query.lock_shared().one(txn).await,
        BatchTransitionLock::Exclusive => batch_query.lock_exclusive().one(txn).await,
    }
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .ok_or(StatusCode::NOT_FOUND)?;

    let mut locked_query = orders::Entity::find().filter(orders::Column::OrderId.eq(order_id));
    if let Some(trader_id) = trader_id {
        locked_query = locked_query.filter(orders::Column::TraderId.eq(trader_id));
    }
    let order = locked_query
        .lock_exclusive()
        .one(txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;

    Ok(LockedOrder { order, batch })
}

pub(crate) fn ensure_order_status(
    order: &orders::Model,
    allowed: &[OrderStatus],
) -> Result<(), StatusCode> {
    if allowed.contains(&order.status) {
        Ok(())
    } else {
        Err(StatusCode::CONFLICT)
    }
}

/// Apply `changes` only if the row still has `expected` status, then return
/// the updated row from inside the same transaction. Zero matching rows is a
/// conflict, never a silent success.
pub(crate) async fn update_order_conditionally(
    txn: &DatabaseTransaction,
    order_id: i32,
    expected: OrderStatus,
    changes: orders::ActiveModel,
) -> Result<orders::Model, StatusCode> {
    let result = orders::Entity::update_many()
        .set(changes)
        .filter(orders::Column::OrderId.eq(order_id))
        .filter(orders::Column::Status.eq(expected))
        .exec(txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    if result.rows_affected != 1 {
        return Err(StatusCode::CONFLICT);
    }

    orders::Entity::find_by_id(order_id)
        .one(txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::INTERNAL_SERVER_ERROR)
}

/// Dedicated batch-closure expiry: lock pending orders in a stable order and
/// expire each one with a guarded status update plus the system audit entry.
pub(crate) async fn expire_pending_orders_for_batch(
    txn: &DatabaseTransaction,
    batch_id: i32,
) -> Result<Vec<i32>, StatusCode> {
    let pending_orders = orders::Entity::find()
        .filter(orders::Column::BatchId.eq(batch_id))
        .filter(orders::Column::Status.eq(OrderStatus::Pending))
        .order_by_asc(orders::Column::OrderId)
        .lock_exclusive()
        .all(txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let expired_at = Utc::now();
    let mut expired_ids = Vec::with_capacity(pending_orders.len());

    for order in pending_orders {
        let changes = orders::ActiveModel {
            status: Set(OrderStatus::Expired),
            expired_at: Set(Some(expired_at.into())),
            ..Default::default()
        };
        update_order_conditionally(txn, order.order_id, OrderStatus::Pending, changes).await?;

        let audit = audit_log::ActiveModel {
            order_id: Set(order.order_id),
            actor_type: Set("system".to_string()),
            actor_id: Set(0),
            action: Set("status_change".to_string()),
            field_changed: Set(Some("status".to_string())),
            old_value: Set(Some("PENDING".to_string())),
            new_value: Set(Some("EXPIRED".to_string())),
            ..Default::default()
        };
        audit
            .insert(txn)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

        expired_ids.push(order.order_id);
    }

    Ok(expired_ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order_with_status(status: OrderStatus) -> orders::Model {
        orders::Model {
            order_id: 1,
            inquiry_number: "INQ-TEST".to_string(),
            trader_id: 1,
            batch_id: 1,
            timeslot_id: 1,
            requested_weight: Default::default(),
            status,
            actual_weight: None,
            actual_birds: None,
            entry_rate: None,
            total_amount: None,
            rejection_reason: None,
            created_at: Utc::now().into(),
            weight_entered_at: None,
            confirmed_at: None,
            cancelled_at: None,
            rejected_at: None,
            expired_at: None,
        }
    }

    #[test]
    fn only_allowed_source_statuses_can_transition() {
        let pending = order_with_status(OrderStatus::Pending);
        assert_eq!(
            ensure_order_status(&pending, &[OrderStatus::Pending]),
            Ok(())
        );
        assert_eq!(
            ensure_order_status(&pending, &[OrderStatus::WeightEntered]),
            Err(StatusCode::CONFLICT)
        );

        let confirmed = order_with_status(OrderStatus::Confirmed);
        for expected in [OrderStatus::Pending, OrderStatus::WeightEntered] {
            assert_eq!(
                ensure_order_status(&confirmed, &[expected]),
                Err(StatusCode::CONFLICT)
            );
        }
    }
}
