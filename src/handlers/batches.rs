use crate::handlers::bird_ledger::{
    apply_bird_movement, lock_inventory_row, lock_stock_receipt_row, whole_nonnegative_i32,
    whole_positive_i32, BirdLedgerError, BirdMovementInput, BirdMovementKind,
};
use crate::handlers::lot_valuation::relieve_lot;
use crate::handlers::order_transitions::expire_pending_orders_for_batch;
use crate::models::{ActivateBatchPayload, CreateBatch, CreateFarmBatch};
use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    Json,
};
use chrono::Utc;
use entity::batch_allocation_lines;
use entity::batch_allocations;
use entity::batch_requirements;
use entity::batches;
use entity::farms;
use entity::inventory;
use entity::inventory_movements;
use entity::items;
use entity::ledger_entries;
use entity::production_lines;
use entity::sea_orm_active_enums::BatchStatus;
use entity::sea_orm_active_enums::ItemCategory;
use entity::sea_orm_active_enums::MovementType;
use entity::sea_orm_active_enums::RequirementStatus;
use entity::stock_receipts;
use sea_orm::prelude::Decimal;
use sea_orm::sea_query::{Condition, Expr};
use sea_orm::{
    ActiveModelTrait, ColumnTrait, DatabaseConnection, DatabaseTransaction, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect, Set, TransactionTrait,
};
use uuid::Uuid;

pub async fn create_batch(
    State(db): State<DatabaseConnection>,
    Extension(sub): Extension<String>,
    Json(payload): Json<CreateBatch>,
) -> Result<Json<batches::Model>, StatusCode> {
    let actor_id = sub.parse::<i32>().map_err(|_| StatusCode::UNAUTHORIZED)?;
    // Use transaction for data consistency
    let txn = db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    match create_batch_with_transaction(&txn, actor_id, payload).await {
        Ok(batch) => {
            txn.commit()
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            Ok(Json(batch))
        }
        Err(err) => {
            let _ = txn.rollback().await;
            eprintln!("Failed to create batch: {}", err);
            Err(StatusCode::BAD_REQUEST)
        }
    }
}

async fn create_batch_with_transaction(
    txn: &DatabaseTransaction,
    actor_id: i32,
    payload: CreateBatch,
) -> Result<batches::Model, String> {
    if payload.initial_bird_count <= 0 {
        return Err("Initial bird count must be greater than zero".to_string());
    }
    let chick_item_code = payload
        .chick_item_code
        .first()
        .cloned()
        .ok_or_else(|| "At least one chick item code is required".to_string())?;

    // 1. Validate chick item exists and is actually a chick
    let item = items::Entity::find_by_id(&chick_item_code)
        .one(txn)
        .await
        .map_err(|e| format!("Failed to fetch item {}: {}", chick_item_code, e))?
        .ok_or_else(|| format!("Item {} not found", chick_item_code))?;

    if item.item_category != ItemCategory::Chicks {
        return Err(format!("Item {} is not a chick item", chick_item_code));
    }

    // 2. Lock inventory and check whole-bird availability. Locking the shared
    // inventory row serialises chick allocations for different batches.
    let inventory = lock_inventory_row(txn, &chick_item_code)
        .await
        .map_err(|e| e.to_string())?;
    let available_chicks = whole_nonnegative_i32(inventory.current_qty, "Chick inventory quantity")
        .map_err(|e| e.to_string())?;
    if available_chicks < payload.initial_bird_count {
        return Err(format!(
            "Insufficient stock for {}. Required: {}, Available: {}",
            chick_item_code, payload.initial_bird_count, inventory.current_qty
        ));
    }

    // 3. Create the batch
    let new_batch = batches::ActiveModel {
        line_id: Set(payload.line_id),
        supervisor_id: Set(payload.supervisor_id),
        farmer_id: Set(payload.farmer_id),
        start_date: Set(payload.start_date),
        end_date: Set(payload.end_date),
        initial_bird_count: Set(payload.initial_bird_count),
        current_bird_count: Set(0),
        bird_ledger_opening_count: Set(Some(payload.initial_bird_count)),
        bird_ledger_reconciled_at: Set(Some(Utc::now().into())),
        bird_ledger_reconciled_by: Set(Some(actor_id)),
        ..Default::default()
    };

    let batch_model = new_batch
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to create batch: {}", e))?;

    // Record the opening placement as the first signed movement. The batch row
    // starts at 0 in this transaction and the shared path raises it to the
    // initial count atomically.
    apply_bird_movement(
        txn,
        BirdMovementInput {
            batch_id: batch_model.batch_id,
            kind: BirdMovementKind::Initial,
            delta: payload.initial_bird_count,
            movement_date: payload.start_date,
            actor_id: Some(actor_id),
            source_table: "batches",
            source_id: batch_model.batch_id,
            reverses_movement_id: None,
            notes: format!(
                "Opening placement of {} chicks for batch {}",
                payload.initial_bird_count, batch_model.batch_id
            ),
        },
    )
    .await
    .map_err(|e: BirdLedgerError| e.to_string())?;

    let requirement = batch_requirements::ActiveModel {
        requirement_id: Default::default(),
        batch_id: Set(batch_model.batch_id),
        line_id: Set(payload.line_id),
        supervisor_id: Set(payload.supervisor_id),
        item_code: Set(chick_item_code.clone()),
        quantity: Set(Decimal::from(payload.initial_bird_count)),
        status: Set(RequirementStatus::Accept),
        request_date: Set(Utc::now().date_naive()),
    };

    let requirement_model = requirement
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to create batch requirement: {}", e))?;

    // 4. Create allocation record for the batch
    let allocation = batch_allocations::ActiveModel {
        allocation_id: Default::default(),
        requirement_id: Set(Some(requirement_model.requirement_id)),
        allocated_qty: Set(payload.initial_bird_count.into()),
        allocation_date: Set(Utc::now().date_naive()),
        allocated_value: Set(Decimal::ZERO), // Will be updated after FIFO allocation
        allocated_by: Set(actor_id),
    };

    let allocation_model = allocation
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to create allocation: {}", e))?;

    // 5. Update inventory (deduct allocated qty)
    let mut active_inv: inventory::ActiveModel = inventory.into();
    let current = active_inv.current_qty.take().unwrap_or_default();
    active_inv.current_qty = Set(current - Decimal::from(payload.initial_bird_count));
    active_inv.last_updated = Set(Utc::now().into());

    active_inv
        .update(txn)
        .await
        .map_err(|e| format!("Failed to update inventory: {}", e))?;

    // 6. Insert inventory movement (OUT)
    let movement = inventory_movements::ActiveModel {
        movement_id: Default::default(),
        item_code: Set(chick_item_code.clone()),
        movement_type: Set(MovementType::Allocation),
        qty_change: Set(Decimal::from(payload.initial_bird_count) * Decimal::from(-1)),
        reference_id: Set(Some(batch_model.batch_id)),
        movement_date: Set(Utc::now().into()),
    };

    movement
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to insert inventory movement: {}", e))?;

    // 7. FIFO allocation from stock_receipts -> batch_allocation_lines
    let mut qty_to_allocate = payload.initial_bird_count;
    let mut total_value = Decimal::ZERO;

    // Lock candidate lots deterministically by lot_id, then process FIFO.
    let mut receipt_rows = stock_receipts::Entity::find()
        .filter(stock_receipts::Column::ItemCode.eq(&chick_item_code))
        .filter(stock_receipts::Column::RemainingQty.gt(Decimal::ZERO))
        .order_by_asc(stock_receipts::Column::LotId)
        .all(txn)
        .await
        .map_err(|e| format!("Failed to fetch stock receipts: {}", e))?;
    let mut locked_receipts = Vec::with_capacity(receipt_rows.len());
    for row in receipt_rows.drain(..) {
        locked_receipts.push(
            lock_stock_receipt_row(txn, row.lot_id)
                .await
                .map_err(|e| e.to_string())?,
        );
    }
    locked_receipts.sort_by(|a, b| (a.received_date, a.lot_id).cmp(&(b.received_date, b.lot_id)));

    for receipt in locked_receipts {
        if qty_to_allocate <= 0 {
            break;
        }
        if receipt.item_code != chick_item_code {
            return Err(format!(
                "Lot {} item {} does not match chick item {}",
                receipt.lot_id, receipt.item_code, chick_item_code
            ));
        }
        let remaining_whole =
            whole_nonnegative_i32(receipt.remaining_qty, "Chick lot remaining quantity")
                .map_err(|e| e.to_string())?;
        let take_i32 = std::cmp::min(remaining_whole, qty_to_allocate);
        let take_dec = Decimal::from(take_i32);
        whole_positive_i32(take_dec, "FIFO chick allocation quantity")
            .map_err(|e| e.to_string())?;

        let line_value = relieve_lot(txn, &receipt, take_dec).await?;

        // Insert allocation line
        let line = batch_allocation_lines::ActiveModel {
            allocation_line_id: Default::default(),
            allocation_id: Set(allocation_model.allocation_id),
            batch_id: Set(Some(batch_model.batch_id)),
            lot_id: Set(receipt.lot_id),
            qty: Set(take_dec),
            unit_cost: Set(receipt.unit_cost),
            line_value: Set(line_value),
        };
        line.insert(txn)
            .await
            .map_err(|e| format!("Failed to insert allocation line: {}", e))?;

        // Update lot remaining qty from the locked row.
        let mut receipt_active: stock_receipts::ActiveModel = receipt.into();
        receipt_active.remaining_qty = Set(receipt_active.remaining_qty.take().unwrap() - take_dec);
        receipt_active
            .update(txn)
            .await
            .map_err(|e| format!("Failed to update stock receipt: {}", e))?;

        total_value += line_value;
        qty_to_allocate -= take_i32;
    }

    // Update allocation with total monetary worth
    let mut alloc_update: batch_allocations::ActiveModel = allocation_model.clone().into();
    alloc_update.allocated_value = Set(total_value);
    alloc_update
        .update(txn)
        .await
        .map_err(|e| format!("Failed to update allocation value: {}", e))?;

    // Check if we have shortage (like in approve_and_allocate)
    if qty_to_allocate > 0 {
        return Err(format!(
            "Partial allocation: shortage of {} units for item {}",
            qty_to_allocate, chick_item_code
        ));
    }

    // 8. Create ledger entries
    let txn_group_id = Uuid::new_v4();

    // For chicks: inventory-chicks (104) -> farm-expense (107)
    let asset_account_id = 104i32; // inventory-chicks
    let expense_account_id = 107i32; // farm-expense

    // Credit entry (reduce asset)
    let credit_entry = ledger_entries::ActiveModel {
        entry_id: Default::default(),
        account_id: Set(asset_account_id),
        debit: Set(None),
        credit: Set(Some(total_value)),
        txn_date: Set(Utc::now().date_naive()),
        reference_table: Set(Some("batches".into())),
        reference_id: Set(Some(batch_model.batch_id)),
        narration: Set(Some(format!(
            "Chick allocation for batch {} - Item: {}",
            batch_model.batch_id, chick_item_code
        ))),
        txn_group_id: Set(txn_group_id),
        created_by: Set(Some(actor_id)),
        created_at: Set(Utc::now().into()),
    };

    credit_entry
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to insert credit entry: {}", e))?;

    // Debit entry (increase expense)
    let debit_entry = ledger_entries::ActiveModel {
        entry_id: Default::default(),
        account_id: Set(expense_account_id),
        debit: Set(Some(total_value)),
        credit: Set(None),
        txn_date: Set(Utc::now().date_naive()),
        reference_table: Set(Some("batches".into())),
        reference_id: Set(Some(batch_model.batch_id)),
        narration: Set(Some(format!(
            "Chick expense for batch {} - Item: {}",
            batch_model.batch_id, chick_item_code
        ))),
        txn_group_id: Set(txn_group_id),
        created_by: Set(Some(actor_id)),
        created_at: Set(Utc::now().into()),
    };

    debit_entry
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to insert debit entry: {}", e))?;

    // 9. Update ledger account balances
    crate::handlers::purchases::update_account_balances(
        txn,
        vec![
            (asset_account_id, total_value, false),
            (expense_account_id, total_value, true),
        ],
    )
    .await
    .map_err(|_| "Failed to update inventory and expense balances".to_string())?;

    // Return the batch row with the authoritative post-movement bird counts.
    let batch_model = batches::Entity::find_by_id(batch_model.batch_id)
        .one(txn)
        .await
        .map_err(|e| format!("Failed to reload batch: {}", e))?
        .ok_or_else(|| format!("Batch {} not found after creation", batch_model.batch_id))?;

    Ok(batch_model)
}

/// POST /insert/batches/{farm_id}
/// Creates a live-selling batch for the given farm (status=open).
/// Legacy growing-cycle fields are filled with defaults.
pub async fn create_farm_batch_handler(
    State(db): State<DatabaseConnection>,
    Path(farm_id): Path<i32>,
    Extension(actor_id): Extension<String>,
    Json(payload): Json<CreateFarmBatch>,
) -> Result<Json<batches::Model>, StatusCode> {
    let farm = farms::Entity::find_by_id(farm_id)
        .one(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;

    let supervisor_id = actor_id
        .parse::<i32>()
        .map_err(|_| StatusCode::BAD_REQUEST)?;

    // line_id has a NOT NULL FK to production_lines; default to the first one
    let line_id = match payload.line_id {
        Some(line_id) => line_id,
        None => {
            production_lines::Entity::find()
                .order_by_asc(production_lines::Column::LineId)
                .one(&db)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
                .ok_or(StatusCode::INTERNAL_SERVER_ERROR)?
                .line_id
        }
    };

    let new_batch = batches::ActiveModel {
        line_id: Set(line_id),
        supervisor_id: Set(supervisor_id),
        farmer_id: Set(farm.farmer_id),
        start_date: Set(payload.start_date),
        end_date: Set(payload.start_date),
        initial_bird_count: Set(0),
        current_bird_count: Set(0),
        status: Set(Some(BatchStatus::Open)),
        farm_id: Set(Some(farm_id)),
        bird_ledger_opening_count: Set(Some(0)),
        bird_ledger_reconciled_at: Set(Some(Utc::now().into())),
        bird_ledger_reconciled_by: Set(Some(supervisor_id)),
        ..Default::default()
    };

    new_batch.insert(&db).await.map(Json).map_err(|e| {
        eprintln!("Failed to create batch: {}", e);
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

/// POST /insert/batches/{id}/activate
/// Sets avg_body_weight and moves status open -> live via a guarded transition.
pub async fn activate_batch_handler(
    State(db): State<DatabaseConnection>,
    Path(batch_id): Path<i32>,
    Json(payload): Json<ActivateBatchPayload>,
) -> Result<Json<batches::Model>, StatusCode> {
    let txn = db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    match batches::Entity::find_by_id(batch_id)
        .lock_exclusive()
        .one(&txn)
        .await
    {
        Ok(Some(_)) => {}
        Ok(None) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::NOT_FOUND);
        }
        Err(_) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    let changes = batches::ActiveModel {
        status: Set(Some(BatchStatus::Live)),
        avg_body_weight: Set(Some(payload.avg_body_weight)),
        activated_at: Set(Some(Utc::now().into())),
        ..Default::default()
    };
    match batches::Entity::update_many()
        .set(changes)
        .filter(batches::Column::BatchId.eq(batch_id))
        .filter(batches::Column::Status.eq(BatchStatus::Open))
        .exec(&txn)
        .await
    {
        Ok(result) if result.rows_affected == 1 => {}
        Ok(_) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::CONFLICT);
        }
        Err(_) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    let updated = match batches::Entity::find_by_id(batch_id).one(&txn).await {
        Ok(Some(batch)) => batch,
        Ok(None) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::NOT_FOUND);
        }
        Err(_) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    txn.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(updated))
}

/// Stop taking new bookings without closing the production batch.
pub async fn stop_bookings_handler(
    State(db): State<DatabaseConnection>,
    Path(batch_id): Path<i32>,
) -> Result<Json<batches::Model>, StatusCode> {
    let txn = db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let batch = batches::Entity::find_by_id(batch_id)
        .lock_exclusive()
        .one(&txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;

    if batch.status != Some(BatchStatus::Live) {
        return Err(StatusCode::CONFLICT);
    }

    let mut active: batches::ActiveModel = batch.into();
    active.status = Set(Some(BatchStatus::Open));
    let updated = active
        .update(&txn)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    txn.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(updated))
}

/// POST /insert/batches/{id}/close
/// Moves status -> closed and auto-expires any still-PENDING orders on the batch.
pub async fn close_batch_handler(
    State(db): State<DatabaseConnection>,
    Path(batch_id): Path<i32>,
) -> Result<Json<batches::Model>, StatusCode> {
    let txn = db
        .begin()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    // Serialize with booking creation (batch FOR SHARE) and all order
    // transitions (batch first), then validate under the lock.
    let batch = match batches::Entity::find_by_id(batch_id)
        .lock_exclusive()
        .one(&txn)
        .await
    {
        Ok(Some(batch)) => batch,
        Ok(None) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::NOT_FOUND);
        }
        Err(_) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    if batch.status == Some(BatchStatus::Closed) {
        let _ = txn.rollback().await;
        return Err(StatusCode::CONFLICT);
    }

    let closed_at = Utc::now();
    let changes = batches::ActiveModel {
        status: Set(Some(BatchStatus::Closed)),
        closed_at: Set(Some(closed_at.into())),
        ..Default::default()
    };
    match batches::Entity::update_many()
        .set(changes)
        .filter(batches::Column::BatchId.eq(batch_id))
        .filter(
            Condition::any()
                .add(Expr::col(batches::Column::Status).is_null())
                .add(batches::Column::Status.ne(BatchStatus::Closed)),
        )
        .exec(&txn)
        .await
    {
        Ok(result) if result.rows_affected == 1 => {}
        Ok(_) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::CONFLICT);
        }
        Err(_) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    }

    if let Err(status) = expire_pending_orders_for_batch(&txn, batch_id).await {
        let _ = txn.rollback().await;
        return Err(status);
    }

    let updated = match batches::Entity::find_by_id(batch_id).one(&txn).await {
        Ok(Some(batch)) => batch,
        Ok(None) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::NOT_FOUND);
        }
        Err(_) => {
            let _ = txn.rollback().await;
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };

    txn.commit()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    Ok(Json(updated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::test_support::{
        insert_batch, insert_order, insert_reference_rows, test_db,
    };
    use entity::sea_orm_active_enums::OrderStatus;
    use entity::{audit_log, orders};
    use sea_orm::{ConnectionTrait, DbBackend, Statement};

    #[tokio::test]
    async fn close_batch_expires_pending_orders_and_preserves_weight_entered() {
        let db = test_db().await;
        insert_reference_rows(&db).await;
        insert_batch(&db, 1, BatchStatus::Live, None).await;
        let pending = insert_order(&db, 10, 1, OrderStatus::Pending).await;
        let weight = insert_order(&db, 11, 1, OrderStatus::WeightEntered).await;

        let response = close_batch_handler(State(db.clone()), Path(1))
            .await
            .expect("close should succeed");
        assert_eq!(response.0.status, Some(BatchStatus::Closed));
        assert!(response.0.closed_at.is_some());

        let pending_after = orders::Entity::find_by_id(pending.order_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pending_after.status, OrderStatus::Expired);
        assert!(pending_after.expired_at.is_some());
        assert_eq!(pending_after.actual_weight, pending.actual_weight);

        let weight_after = orders::Entity::find_by_id(weight.order_id)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(weight_after.status, OrderStatus::WeightEntered);
        assert_eq!(weight_after.weight_entered_at, weight.weight_entered_at);
        assert!(weight_after.expired_at.is_none());

        let pending_audits = audit_log::Entity::find()
            .filter(audit_log::Column::OrderId.eq(pending.order_id))
            .all(&db)
            .await
            .unwrap();
        assert_eq!(pending_audits.len(), 1);
        assert_eq!(pending_audits[0].actor_type, "system");
        assert_eq!(pending_audits[0].actor_id, 0);
        assert_eq!(pending_audits[0].action, "status_change");
        assert_eq!(pending_audits[0].old_value.as_deref(), Some("PENDING"));
        assert_eq!(pending_audits[0].new_value.as_deref(), Some("EXPIRED"));

        let weight_audits = audit_log::Entity::find()
            .filter(audit_log::Column::OrderId.eq(weight.order_id))
            .all(&db)
            .await
            .unwrap();
        assert!(weight_audits.is_empty());
    }

    #[tokio::test]
    async fn close_batch_rolls_back_when_expiry_audit_fails() {
        let db = test_db().await;
        insert_reference_rows(&db).await;
        insert_batch(&db, 1, BatchStatus::Live, None).await;
        insert_order(&db, 10, 1, OrderStatus::Pending).await;
        db.execute(Statement::from_string(
            DbBackend::Sqlite,
            "CREATE TRIGGER fail_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'audit failure'); END",
        ))
        .await
        .unwrap();

        let result = close_batch_handler(State(db.clone()), Path(1)).await;
        assert_eq!(result.map(|_| ()), Err(StatusCode::INTERNAL_SERVER_ERROR));

        let batch_after = batches::Entity::find_by_id(1)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch_after.status, Some(BatchStatus::Live));
        assert!(batch_after.closed_at.is_none());
        let order_after = orders::Entity::find_by_id(10)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(order_after.status, OrderStatus::Pending);
        assert!(order_after.expired_at.is_none());
    }

    #[tokio::test]
    async fn activate_batch_guards_against_reopening_a_closed_batch() {
        let db = test_db().await;
        insert_reference_rows(&db).await;
        insert_batch(&db, 1, BatchStatus::Open, None).await;
        let activated = activate_batch_handler(
            State(db.clone()),
            Path(1),
            Json(ActivateBatchPayload {
                avg_body_weight: Decimal::from(3),
            }),
        )
        .await
        .expect("open batch activation should succeed");
        assert_eq!(activated.0.status, Some(BatchStatus::Live));
        assert_eq!(activated.0.avg_body_weight, Some(Decimal::from(3)));

        insert_batch(
            &db,
            2,
            BatchStatus::Closed,
            Some(crate::handlers::test_support::ts()),
        )
        .await;
        let stale = activate_batch_handler(
            State(db.clone()),
            Path(2),
            Json(ActivateBatchPayload {
                avg_body_weight: Decimal::from(4),
            }),
        )
        .await;
        assert_eq!(stale.map(|_| ()), Err(StatusCode::CONFLICT));
        let batch_after = batches::Entity::find_by_id(2)
            .one(&db)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(batch_after.status, Some(BatchStatus::Closed));
        assert_eq!(batch_after.avg_body_weight, Some(Decimal::from(2)));
        assert!(batch_after.activated_at.is_none());
    }
}
