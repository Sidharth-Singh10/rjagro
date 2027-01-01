use axum::{
    extract::{Extension, Path, State},
    http::StatusCode,
    response::IntoResponse,
    Json,
};
use entity::{
    batch_allocation_lines, batch_allocations, batch_closure_summary, batches, bird_count_history,
    items, ledger_entries,
    sea_orm_active_enums::{ItemCategory, RequirementStatus},
    stock_receipts, stock_returns,
};
use entity::{
    batch_requirements, inventory, inventory_movements, sea_orm_active_enums::MovementType,
};
use sea_orm::{
    prelude::Decimal, ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseConnection,
    DatabaseTransaction, DbBackend, EntityTrait, QueryFilter, QuerySelect, Set, TransactionTrait,
};
use uuid::Uuid;

use crate::handlers::batch_sales::compute_total_expenses;
use crate::handlers::bird_ledger::{
    apply_bird_movement, lock_batch_row, lock_inventory_row, lock_reconciled_batch,
    lock_stock_receipt_row, reverse_if_ledgered, whole_nonnegative_i32, whole_positive_i32,
    BirdLedgerError, BirdMovementInput, BirdMovementKind,
};
use crate::handlers::lot_valuation::{relieve_lot, return_value_for_line};
use crate::handlers::purchases::update_account_balance;
use crate::models::{ApprovePayload, CreateStockReturn, ResponseMessage};

async fn lock_requirement_row(
    txn: &DatabaseTransaction,
    requirement_id: i32,
) -> Result<Option<batch_requirements::Model>, String> {
    let query = batch_requirements::Entity::find_by_id(requirement_id);
    if txn.get_database_backend() == DbBackend::Postgres {
        query
            .lock_exclusive()
            .one(txn)
            .await
            .map_err(|e| format!("Failed to lock requirement {}: {}", requirement_id, e))
    } else {
        query
            .one(txn)
            .await
            .map_err(|e| format!("Failed to fetch requirement {}: {}", requirement_id, e))
    }
}

pub async fn decline_batch_requirement_handler(
    Path(requirement_id): Path<i32>,
    State(db): State<DatabaseConnection>,
) -> impl IntoResponse {
    let txn = match db.begin().await {
        Ok(txn) => txn,
        Err(e) => {
            eprintln!("Failed to start transaction: {}", e);
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };

    let requirement = match lock_requirement_row(&txn, requirement_id).await {
        Ok(Some(requirement)) => requirement,
        Ok(None) => {
            let _ = txn.rollback().await;
            return (
                StatusCode::NOT_FOUND,
                Json(ResponseMessage {
                    message: format!("Requirement {} not found", requirement_id),
                }),
            )
                .into_response();
        }
        Err(e) => {
            eprintln!("{}", e);
            let _ = txn.rollback().await;
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };

    if requirement.status != RequirementStatus::Pending {
        let _ = txn.rollback().await;
        return (
            StatusCode::BAD_REQUEST,
            Json(ResponseMessage {
                message: format!(
                    "Requirement {} cannot be declined — current status is {:?}",
                    requirement_id, requirement.status
                ),
            }),
        )
            .into_response();
    }

    // Conditional update so a concurrent approval/decline can never be
    // overwritten by a stale decision.
    let updated = batch_requirements::Entity::update_many()
        // Use the model so SeaORM casts the value to PostgreSQL's requirement_status.
        .set(batch_requirements::ActiveModel {
            status: Set(RequirementStatus::Decline),
            ..Default::default()
        })
        .filter(batch_requirements::Column::RequirementId.eq(requirement_id))
        .filter(batch_requirements::Column::Status.eq(RequirementStatus::Pending))
        .exec(&txn)
        .await;
    match updated {
        Ok(res) if res.rows_affected == 1 => {}
        Ok(_) => {
            let _ = txn.rollback().await;
            return (
                StatusCode::CONFLICT,
                Json(ResponseMessage {
                    message: format!("Requirement {} was already decided", requirement_id),
                }),
            )
                .into_response();
        }
        Err(e) => {
            eprintln!("Failed to update requirement {}: {}", requirement_id, e);
            let _ = txn.rollback().await;
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }

    if let Err(e) = txn.commit().await {
        eprintln!("Transaction commit failed: {}", e);
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    (
        StatusCode::OK,
        Json(ResponseMessage {
            message: format!("Requirement {} declined successfully", requirement_id),
        }),
    )
        .into_response()
}

pub async fn approve_batch_requirement_handler(
    State(db): State<DatabaseConnection>,
    Extension(sub): Extension<String>,
    Json(payload): Json<ApprovePayload>,
) -> impl IntoResponse {
    let requirement_id = payload.requirement_id;
    approve_batch_requirement_inner(requirement_id, db, sub, payload).await
}

/// Route-ID variant: rejects a payload whose requirement_id disagrees with the
/// URL parameter before opening a transaction.
pub async fn approve_batch_requirement_by_id_handler(
    Path(requirement_id): Path<i32>,
    State(db): State<DatabaseConnection>,
    Extension(sub): Extension<String>,
    Json(payload): Json<ApprovePayload>,
) -> impl IntoResponse {
    if payload.requirement_id != requirement_id {
        return (
            StatusCode::BAD_REQUEST,
            Json(ResponseMessage {
                message: format!(
                    "Payload requirement {} does not match route requirement {}",
                    payload.requirement_id, requirement_id
                ),
            }),
        )
            .into_response();
    }
    approve_batch_requirement_inner(requirement_id, db, sub, payload).await
}

async fn approve_batch_requirement_inner(
    requirement_id: i32,
    db: DatabaseConnection,
    sub: String,
    payload: ApprovePayload,
) -> axum::response::Response {
    let actor_id = match sub.parse::<i32>() {
        Ok(id) => id,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    match db.begin().await {
        Ok(txn) => {
            let result = approve_and_allocate(requirement_id, actor_id, payload, &txn).await;

            match result {
                Ok(msg) => {
                    if let Err(e) = txn.commit().await {
                        eprintln!("Transaction commit failed: {}", e);
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    (StatusCode::OK, Json(ResponseMessage { message: msg })).into_response()
                }
                Err(e) => {
                    eprintln!("Transaction failed: {}", e);
                    let _ = txn.rollback().await;
                    StatusCode::INTERNAL_SERVER_ERROR.into_response()
                }
            }
        }
        Err(e) => {
            eprintln!("Failed to start transaction: {}", e);
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn approve_and_allocate(
    requirement_id: i32,
    actor_id: i32,
    payload: ApprovePayload,
    txn: &DatabaseTransaction,
) -> Result<String, String> {
    if payload.requirement_id != requirement_id {
        return Err(format!(
            "Payload requirement {} does not match route requirement {}",
            payload.requirement_id, requirement_id
        ));
    }

    // 1. Read the requirement first to learn its batch/item, then re-read it
    // under lock after taking the batch lock so a stale decision cannot commit.
    let initial_requirement = batch_requirements::Entity::find_by_id(requirement_id)
        .one(txn)
        .await
        .map_err(|e| format!("DB fetch error: {}", e))?
        .ok_or_else(|| format!("Requirement {} not found", requirement_id))?;
    if initial_requirement.status != RequirementStatus::Pending {
        return Err(format!(
            "Requirement {} cannot be approved — current status is {:?}",
            requirement_id, initial_requirement.status
        ));
    }
    let initial_batch_id = initial_requirement.batch_id;
    let item_code = initial_requirement.item_code.clone();

    // Every line must be a positive allocation with a unique lot. The
    // aggregate sum is computed only from validated lines so it can never
    // diverge from the lines actually relieved.
    if payload.lines.is_empty() {
        return Err("At least one allocation line is required".to_string());
    }
    let mut seen_lots = std::collections::HashSet::new();
    for line in &payload.lines {
        if line.qty <= Decimal::ZERO {
            return Err(format!(
                "Allocation line quantity must be greater than zero (lot {})",
                line.lot_id
            ));
        }
        if !seen_lots.insert(line.lot_id) {
            return Err(format!("Duplicate allocation line for lot {}", line.lot_id));
        }
    }
    let total_allocated_qty: Decimal = payload.lines.iter().map(|l| l.qty).sum();
    if total_allocated_qty <= Decimal::ZERO {
        return Err("Allocation quantity must be greater than zero".to_string());
    }

    let item = items::Entity::find_by_id(item_code.clone())
        .one(txn)
        .await
        .map_err(|e| {
            tracing::error!("Failed to fetch item {}: {}", item_code, e);
            format!("Failed to fetch item: {}", e)
        })?
        .ok_or_else(|| {
            tracing::error!("Item {} not found", item_code);
            format!("Item {} not found", item_code)
        })?;
    let is_chicks = item.item_category == ItemCategory::Chicks;

    let chick_additions: Option<i32> = if is_chicks {
        // Validate every chick allocation line is a whole bird count, not just
        // that the decimal sum happens to land on a whole number.
        let mut sum = 0i32;
        for line in &payload.lines {
            let qty = whole_positive_i32(line.qty, "Chick allocation line quantity")
                .map_err(|e| e.to_string())?;
            sum = sum
                .checked_add(qty)
                .ok_or_else(|| "Chick allocation quantity overflows".to_string())?;
        }
        Some(sum)
    } else {
        None
    };

    // Lock order: batch (chicks only, reconciliation-gated) -> requirement ->
    // inventory -> lots. Feed/medicine is never blocked by a missing bird
    // opening reconciliation.
    if is_chicks {
        lock_reconciled_batch(txn, initial_batch_id)
            .await
            .map_err(|e| e.to_string())?;
    }

    let requirement = lock_requirement_row(txn, requirement_id)
        .await?
        .ok_or_else(|| format!("Requirement {} not found", requirement_id))?;
    if requirement.status != RequirementStatus::Pending {
        return Err(format!(
            "Requirement {} cannot be approved — current status is {:?}",
            requirement_id, requirement.status
        ));
    }
    if requirement.batch_id != initial_batch_id {
        return Err(format!(
            "Requirement {} batch changed while approving",
            requirement_id
        ));
    }

    // 2. Claim the pending requirement atomically.
    let updated = batch_requirements::Entity::update_many()
        .set(batch_requirements::ActiveModel {
            status: Set(RequirementStatus::Accept),
            ..Default::default()
        })
        .filter(batch_requirements::Column::RequirementId.eq(requirement_id))
        .filter(batch_requirements::Column::Status.eq(RequirementStatus::Pending))
        .exec(txn)
        .await
        .map_err(|e| format!("Failed to update requirement: {}", e))?;
    if updated.rows_affected != 1 {
        return Err(format!(
            "Requirement {} was already decided",
            requirement_id
        ));
    }

    // 3. Insert allocation
    let allocation = batch_allocations::ActiveModel {
        allocation_id: Default::default(),
        requirement_id: Set(Some(payload.requirement_id)),
        allocated_qty: Set(total_allocated_qty),
        allocation_date: Set(payload.allocation_date),
        allocated_value: Set(Decimal::ZERO), // to be updated after allocation
        allocated_by: Set(actor_id),
    };

    let allocation_model = allocation
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to insert allocation: {}", e))?;

    // 4. Lock the shared inventory row and deduct allocated qty.
    let inv = lock_inventory_row(txn, &requirement.item_code)
        .await
        .map_err(|e| e.to_string())?;
    let current = inv.current_qty;
    if is_chicks {
        whole_nonnegative_i32(current, "Chick inventory quantity").map_err(|e| e.to_string())?;
    }
    if current < total_allocated_qty {
        return Err(format!(
            "Not enough stock for item {}. Required: {}, Available: {}",
            requirement.item_code, total_allocated_qty, current
        ));
    }
    let mut active_inv: inventory::ActiveModel = inv.into();
    active_inv.current_qty = Set(current - total_allocated_qty);
    active_inv.last_updated = Set(chrono::Utc::now().into());
    active_inv
        .update(txn)
        .await
        .map_err(|e| format!("Failed to update inventory: {}", e))?;

    // 5. Insert inventory movement (OUT)
    let movement = inventory_movements::ActiveModel {
        movement_id: Default::default(),
        item_code: Set(requirement.item_code.clone()),
        movement_type: Set(MovementType::Allocation),
        qty_change: Set(-total_allocated_qty),
        reference_id: Set(Some(allocation_model.allocation_id)),
        movement_date: Set(chrono::Utc::now().into()),
        ..Default::default()
    };

    movement
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to insert inventory movement: {}", e))?;

    // -----------------------------------------------------------
    // 6. Manual lot allocation from stock_receipts -> batch_allocation_lines
    // -----------------------------------------------------------
    let mut total_value = Decimal::ZERO;

    // Lock every referenced lot in deterministic lot_id order before touching
    // any of them, so different batches sharing lots cannot race.
    let mut lot_ids: Vec<i32> = payload.lines.iter().map(|l| l.lot_id).collect();
    lot_ids.sort_unstable();
    let mut locked_lots: std::collections::HashMap<i32, stock_receipts::Model> =
        std::collections::HashMap::with_capacity(lot_ids.len());
    for lot_id in lot_ids {
        let receipt = lock_stock_receipt_row(txn, lot_id)
            .await
            .map_err(|e| e.to_string())?;
        if receipt.item_code != requirement.item_code {
            return Err(format!(
                "Lot {} item {} does not match requirement item {}",
                lot_id, receipt.item_code, requirement.item_code
            ));
        }
        if is_chicks {
            whole_nonnegative_i32(receipt.remaining_qty, "Chick lot remaining quantity")
                .map_err(|e| e.to_string())?;
        }
        locked_lots.insert(lot_id, receipt);
    }

    for line in &payload.lines {
        let receipt = locked_lots
            .remove(&line.lot_id)
            .ok_or_else(|| format!("Lot {} not found", line.lot_id))?;
        if receipt.remaining_qty < line.qty {
            return Err(format!(
                "Lot {} has only {} remaining (requested {})",
                line.lot_id, receipt.remaining_qty, line.qty
            ));
        }

        let line_value = relieve_lot(txn, &receipt, line.qty).await?;

        let al = batch_allocation_lines::ActiveModel {
            allocation_line_id: Default::default(),
            allocation_id: Set(allocation_model.allocation_id),
            batch_id: Set(Some(requirement.batch_id)),
            lot_id: Set(line.lot_id),
            qty: Set(line.qty),
            unit_cost: Set(receipt.unit_cost),
            line_value: Set(line_value),
        };
        al.insert(txn)
            .await
            .map_err(|e| format!("Failed to insert allocation line: {}", e))?;

        let remaining_before = receipt.remaining_qty;
        let mut r_active: stock_receipts::ActiveModel = receipt.into();
        r_active.remaining_qty = Set(remaining_before - line.qty);
        r_active
            .update(txn)
            .await
            .map_err(|e| format!("Failed to update stock_receipt {}: {}", line.lot_id, e))?;

        total_value += line_value;
    }

    // Update allocation with monetary worth
    let mut alloc_update: batch_allocations::ActiveModel = allocation_model.clone().into();
    alloc_update.allocated_value = Set(total_value);
    alloc_update
        .update(txn)
        .await
        .map_err(|e| format!("Failed to update allocation value: {}", e))?;

    if total_allocated_qty > Decimal::ZERO {
        let allocated_so_far: Decimal = payload.lines.iter().map(|l| l.qty).sum();
        let remaining = total_allocated_qty - allocated_so_far;
        if remaining > Decimal::ZERO {
            return Err(format!(
                "Partial allocation: {} units not allocated",
                remaining
            ));
        }
    }

    let (asset_account_id, expense_account_id) = match item.item_category {
        ItemCategory::Medicine => (102_i32, 107_i32), // inventory-medicine -> farm-expense
        ItemCategory::Feed => (103_i32, 107_i32),     // inventory-feed -> farm-expense
        ItemCategory::Chicks => (104_i32, 107_i32),   // inventory-chicks -> farm-expense
        ItemCategory::FinishedBirds => (105_i32, 107_i32), // this is wrong
    };

    if let Some(additions_i32) = chick_additions {
        // The informational history row is a log only; the shared ledger path
        // is the single place that changes the batch balance, so the bird is
        // never counted twice.
        let bird_history = bird_count_history::ActiveModel {
            record_id: Default::default(),
            batch_id: Set(requirement.batch_id),
            record_date: Set(payload.allocation_date),
            deaths: Set(0),
            additions: Set(additions_i32),
            notes: Set(format!(
                "{} birds added on {} (Allocation #{})",
                additions_i32, payload.allocation_date, allocation_model.allocation_id
            )),
            created_at: Set(chrono::Utc::now().into()),
        };

        bird_history
            .insert(txn)
            .await
            .map_err(|e| format!("Failed to insert bird_count_history: {}", e))?;

        apply_bird_movement(
            txn,
            BirdMovementInput {
                batch_id: requirement.batch_id,
                kind: BirdMovementKind::ChickAllocation,
                delta: additions_i32,
                movement_date: payload.allocation_date,
                actor_id: Some(actor_id),
                source_table: "batch_allocations",
                source_id: allocation_model.allocation_id,
                reverses_movement_id: None,
                notes: format!(
                    "{} chicks allocated via requirement {} (allocation #{})",
                    additions_i32, requirement_id, allocation_model.allocation_id
                ),
            },
        )
        .await
        .map_err(|e: BirdLedgerError| e.to_string())?;
    }

    let txn_group_id = Uuid::new_v4();

    let credit_entry = ledger_entries::ActiveModel {
        entry_id: Default::default(),
        account_id: Set(asset_account_id),
        debit: Set(None),
        credit: Set(Some(total_value)),
        txn_date: Set(chrono::Utc::now().date_naive()),
        reference_table: Set(Some("allocations".into())),
        narration: Set(Some(format!(
            "approve of (requirement {})",
            payload.requirement_id
        ))),
        txn_group_id: Set(txn_group_id),
        reference_id: Set(Some(allocation_model.allocation_id)),
        created_by: Set(Some(actor_id)),
        created_at: Set(chrono::Utc::now().into()),
    };

    credit_entry.insert(txn).await.map_err(|e| {
        tracing::error!("Failed to insert credit entry: {}", e);
        format!("Failed to insert credit entry: {}", e)
    })?;

    let debit_entry = ledger_entries::ActiveModel {
        entry_id: Default::default(),
        account_id: Set(expense_account_id),
        debit: Set(Some(total_value)),
        credit: Set(None),
        narration: Set(Some(format!(
            "Allocation of - Req #{}",
            payload.requirement_id
        ))),
        txn_date: Set(chrono::Utc::now().date_naive()),
        reference_table: Set(Some("allocations".into())),
        reference_id: Set(Some(allocation_model.allocation_id)),
        created_by: Set(Some(actor_id)),
        created_at: Set(chrono::Utc::now().into()),
        txn_group_id: Set(txn_group_id),
    };

    debit_entry.insert(txn).await.map_err(|e| {
        tracing::error!("Failed to insert debit entry: {}", e);
        format!("Failed to insert debit entry: {}", e)
    })?;

    crate::handlers::purchases::update_account_balances(
        txn,
        vec![
            (asset_account_id, total_value, false),
            (expense_account_id, total_value, true),
        ],
    )
    .await
    .map_err(|_| "Failed to update inventory and expense balances".to_string())?;

    Ok(format!(
        "Requirement {} approved, allocation created, inventory updated, and movement logged",
        requirement_id
    ))
}

pub async fn create_stock_return(
    State(db): State<DatabaseConnection>,
    Extension(sub): Extension<String>,
    Json(payload): Json<CreateStockReturn>,
) -> impl IntoResponse {
    // Ledger entries and bird movements are attributed to the authenticated
    // user; never fall back to a default actor.
    let created_by = match sub.parse::<i32>() {
        Ok(id) => id,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    // Start transaction
    match db.begin().await {
        Ok(txn) => {
            let result = process_stock_return(payload, created_by, &txn).await;

            match result {
                Ok(msg) => {
                    if let Err(e) = txn.commit().await {
                        eprintln!("Transaction commit failed: {}", e);
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    (StatusCode::CREATED, Json(ResponseMessage { message: msg })).into_response()
                }
                Err(e) => {
                    eprintln!("Transaction failed: {}", e);
                    (
                        StatusCode::BAD_REQUEST,
                        Json(ResponseMessage { message: e }),
                    )
                        .into_response()
                }
            }
        }
        Err(e) => {
            eprintln!("Failed to start transaction: {}", e);
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn process_stock_return(
    payload: CreateStockReturn,
    created_by: i32,
    txn: &DatabaseTransaction,
) -> Result<String, String> {
    // 1. Validate quantity and fetch the allocation line to verify details.
    if payload.return_qty <= Decimal::ZERO {
        return Err("Return quantity must be greater than zero".to_string());
    }

    let initial_line = batch_allocation_lines::Entity::find_by_id(payload.allocation_line_id)
        .one(txn)
        .await
        .map_err(|e| format!("Failed to fetch allocation line: {}", e))?
        .ok_or_else(|| format!("Allocation line {} not found", payload.allocation_line_id))?;

    // 2. Fetch the allocation + requirement + item so we know the owning batch
    // (from the requirement, even when the line.batch_id is NULL) and whether
    // this is a chick (bird-stock) return before acquiring write locks.
    let allocation = batch_allocations::Entity::find_by_id(initial_line.allocation_id)
        .one(txn)
        .await
        .map_err(|e| format!("Failed to fetch allocation: {}", e))?
        .ok_or_else(|| format!("Allocation {} not found", initial_line.allocation_id))?;

    let requirement = entity::batch_requirements::Entity::find()
        .filter(entity::batch_requirements::Column::RequirementId.eq(allocation.requirement_id))
        .one(txn)
        .await
        .map_err(|e| format!("Failed to fetch requirement: {}", e))?
        .ok_or_else(|| {
            format!(
                "Requirement not found for allocation {}",
                allocation.allocation_id
            )
        })?;

    let owning_batch_id = requirement.batch_id;
    if let Some(line_batch_id) = initial_line.batch_id {
        if line_batch_id != owning_batch_id {
            return Err(format!(
                "Allocation line {} batch {} disagrees with requirement batch {}",
                payload.allocation_line_id, line_batch_id, owning_batch_id
            ));
        }
    }
    if payload.batch_id != owning_batch_id {
        return Err(format!(
            "Allocation line {} belongs to batch {} (via requirement), not batch {}",
            payload.allocation_line_id, owning_batch_id, payload.batch_id
        ));
    }

    let item_code = requirement.item_code.clone();
    let item = items::Entity::find_by_id(item_code.clone())
        .one(txn)
        .await
        .map_err(|e| format!("Failed to fetch item: {}", e))?
        .ok_or_else(|| format!("Item {} not found", item_code))?;
    let is_chicks = item.item_category == ItemCategory::Chicks;

    let chick_return_qty: Option<i32> = if is_chicks {
        Some(whole_positive_i32(payload.return_qty, "Return quantity").map_err(|e| e.to_string())?)
    } else {
        None
    };
    // Lock order for batch stock: batch row first, then child rows. Chicks are
    // gated on an explicit bird opening reconciliation; feed/medicine are not.
    if is_chicks {
        lock_reconciled_batch(txn, owning_batch_id)
            .await
            .map_err(|e| e.to_string())?;
    } else {
        lock_batch_row(txn, owning_batch_id)
            .await
            .map_err(|e| e.to_string())?;
    }

    // Lock the allocation line on PostgreSQL so concurrent returns serialise
    // their aggregate cap check.
    let allocation_line = if txn.get_database_backend() == sea_orm::DbBackend::Postgres {
        batch_allocation_lines::Entity::find_by_id(payload.allocation_line_id)
            .lock_exclusive()
            .one(txn)
            .await
    } else {
        batch_allocation_lines::Entity::find_by_id(payload.allocation_line_id)
            .one(txn)
            .await
    }
    .map_err(|e| format!("Failed to fetch allocation line: {}", e))?
    .ok_or_else(|| format!("Allocation line {} not found", payload.allocation_line_id))?;

    if let Some(line_batch_id) = allocation_line.batch_id {
        if line_batch_id != owning_batch_id {
            return Err(format!(
                "Allocation line {} batch {} disagrees with requirement batch {}",
                payload.allocation_line_id, line_batch_id, owning_batch_id
            ));
        }
    }
    if allocation_line.allocation_id != allocation.allocation_id {
        return Err("Allocation line changed while returning stock".to_string());
    }

    // Validate against the *remaining* allocated quantity: earlier returns on
    // the same allocation line count against the cap, so a line can never be
    // returned more than it was allocated.
    let already_returned: Decimal = stock_returns::Entity::find()
        .filter(stock_returns::Column::AllocationLineId.eq(payload.allocation_line_id))
        .all(txn)
        .await
        .map_err(|e| format!("Failed to fetch existing returns: {}", e))?
        .iter()
        .map(|existing| existing.return_qty)
        .sum();

    let returnable_qty = allocation_line.qty - already_returned;
    if payload.return_qty > returnable_qty {
        return Err(format!(
            "Return quantity {} exceeds returnable quantity {} (allocated {}, already returned {}) for allocation line {}",
            payload.return_qty,
            returnable_qty,
            allocation_line.qty,
            already_returned,
            payload.allocation_line_id
        ));
    }

    // Cost always comes from the allocation line (the lot it was allocated
    // from), never from the client payload.
    let unit_cost = allocation_line.unit_cost;
    let computed_return_value =
        return_value_for_line(txn, &allocation_line, payload.return_qty).await?;

    // 3. Insert stock return record (value computed server-side from the line)
    let stock_return = stock_returns::ActiveModel {
        return_id: Default::default(),
        allocation_line_id: Set(payload.allocation_line_id),
        batch_id: Set(owning_batch_id),
        return_qty: Set(payload.return_qty),
        unit_cost: Set(unit_cost),
        return_value: Set(computed_return_value),
        return_date: Set(payload.return_date),
        created_at: Set(chrono::Utc::now().into()),
    };

    let return_model = stock_return
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to insert stock return: {}", e))?;

    // 4. Lock the shared inventory row and add back returned qty.
    let inv = lock_inventory_row(txn, &item_code)
        .await
        .map_err(|e| e.to_string())?;
    let current = inv.current_qty;
    if is_chicks {
        whole_nonnegative_i32(current, "Chick inventory quantity").map_err(|e| e.to_string())?;
    }
    let mut active_inv: inventory::ActiveModel = inv.into();
    active_inv.current_qty = Set(current + payload.return_qty);
    active_inv.last_updated = Set(chrono::Utc::now().into());
    active_inv
        .update(txn)
        .await
        .map_err(|e| format!("Failed to update inventory: {}", e))?;

    // 5. Insert inventory movement (IN - return)
    let movement = inventory_movements::ActiveModel {
        movement_id: Default::default(),
        item_code: Set(item_code.clone()),
        movement_type: Set(MovementType::Adjustment),
        qty_change: Set(payload.return_qty),
        reference_id: Set(Some(return_model.return_id)),
        movement_date: Set(chrono::Utc::now().into()),
        ..Default::default()
    };

    movement
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to insert inventory movement: {}", e))?;

    // 6. Lock and restore stock to the lot (FIFO reversal).
    let receipt = lock_stock_receipt_row(txn, allocation_line.lot_id)
        .await
        .map_err(|e| e.to_string())?;
    if is_chicks {
        whole_nonnegative_i32(receipt.remaining_qty, "Chick lot remaining quantity")
            .map_err(|e| e.to_string())?;
    }
    let remaining_before = receipt.remaining_qty;
    let mut receipt_active: stock_receipts::ActiveModel = receipt.into();
    receipt_active.remaining_qty = Set(remaining_before + payload.return_qty);
    receipt_active
        .update(txn)
        .await
        .map_err(|e| format!("Failed to update stock receipt: {}", e))?;

    // 7. Determine ledger accounts from the item fetched above.
    let (asset_account_id, expense_account_id) = match item.item_category {
        ItemCategory::Medicine => (102_i32, 107_i32),
        ItemCategory::Feed => (103_i32, 107_i32),
        ItemCategory::Chicks => (104_i32, 107_i32),
        ItemCategory::FinishedBirds => (105_i32, 107_i32),
    };

    // 8. Returning chicks takes them out of the batch's live bird stock (and
    // placement count) through the shared append-only ledger. Returned birds
    // are not mortality, so no bird_count_history deaths row is fabricated.
    if let Some(return_qty_i32) = chick_return_qty {
        apply_bird_movement(
            txn,
            BirdMovementInput {
                batch_id: owning_batch_id,
                kind: BirdMovementKind::StockReturn,
                delta: -return_qty_i32,
                movement_date: payload.return_date,
                actor_id: Some(created_by),
                source_table: "stock_returns",
                source_id: return_model.return_id,
                reverses_movement_id: None,
                notes: format!(
                    "{} chicks returned to stock on {} (return #{})",
                    return_qty_i32, payload.return_date, return_model.return_id
                ),
            },
        )
        .await
        .map_err(|e: BirdLedgerError| e.to_string())?;
    }

    // 9. Create ledger entries (reverse the allocation entries)
    let txn_group_id = Uuid::new_v4();

    // Debit asset account (restore inventory value)
    let debit_entry = ledger_entries::ActiveModel {
        entry_id: Default::default(),
        account_id: Set(asset_account_id),
        debit: Set(Some(computed_return_value)),
        credit: Set(None),
        txn_date: Set(chrono::Utc::now().date_naive()),
        reference_table: Set(Some("stock_returns".into())),
        narration: Set(Some(format!(
            "Stock return for allocation line {}",
            payload.allocation_line_id
        ))),
        txn_group_id: Set(txn_group_id),
        reference_id: Set(Some(return_model.return_id)),
        created_at: Set(chrono::Utc::now().into()),
        created_by: Set(Some(created_by)),
        ..Default::default()
    };

    debit_entry
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to insert debit entry: {}", e))?;

    // Credit expense account (reverse the expense)
    let credit_entry = ledger_entries::ActiveModel {
        entry_id: Default::default(),
        account_id: Set(expense_account_id),
        debit: Set(None),
        credit: Set(Some(computed_return_value)),
        txn_date: Set(chrono::Utc::now().date_naive()),
        reference_table: Set(Some("stock_returns".into())),
        narration: Set(Some(format!(
            "Return reversal for allocation line {}",
            payload.allocation_line_id
        ))),
        txn_group_id: Set(txn_group_id),
        reference_id: Set(Some(return_model.return_id)),
        created_at: Set(chrono::Utc::now().into()),
        created_by: Set(Some(created_by)),
        ..Default::default()
    };

    credit_entry
        .insert(txn)
        .await
        .map_err(|e| format!("Failed to insert credit entry: {}", e))?;

    // 10. Update ledger account balances
    crate::handlers::purchases::update_account_balances(
        txn,
        vec![
            (asset_account_id, computed_return_value, true),
            (expense_account_id, computed_return_value, false),
        ],
    )
    .await
    .map_err(|_| "Failed to update inventory and expense balances".to_string())?;

    // 11. Keep the batch closure summary in step with the return, so a return
    // recorded after the batch closed (or after the last sale) does not leave
    // a stale gross profit behind.
    refresh_batch_closure_summary(owning_batch_id, txn).await?;

    Ok(format!(
        "Stock return {} created successfully. Inventory restored, ledger entries reversed, and movements logged.",
        return_model.return_id
    ))
}

/// Recomputes `batch_closure_summary.gross_profit` from the source tables for
/// the given batch, if a summary row already exists. Returns are recorded long
/// after allocation or sale events, so the stored profit would otherwise go
/// stale until the next sale.
async fn refresh_batch_closure_summary(
    batch_id: i32,
    txn: &DatabaseTransaction,
) -> Result<(), String> {
    if let Some(summary) = batch_closure_summary::Entity::find()
        .filter(batch_closure_summary::Column::BatchId.eq(batch_id))
        .one(txn)
        .await
        .map_err(|e| format!("Failed to fetch batch closure summary: {}", e))?
    {
        let total_expenses = compute_total_expenses(txn, batch_id)
            .await
            .map_err(|e| format!("Failed to recompute batch expenses: {}", e))?;
        let revenue = summary.revenue;
        let batch = batches::Entity::find_by_id(batch_id)
            .one(txn)
            .await
            .map_err(|e| format!("Failed to fetch batch for closure summary: {}", e))?;
        let mut active: batch_closure_summary::ActiveModel = summary.into();
        active.gross_profit = Set(revenue - total_expenses);
        if let Some(batch) = batch {
            // Only sync stock counts for reconciled batches; legacy
            // unreconciled summaries remain untouched until opening reconcile.
            if batch.bird_ledger_reconciled_at.is_some() {
                active.available_chicken_count = Set(batch.current_bird_count);
                active.initial_chicken_count = Set(batch.initial_bird_count);
            }
        }
        active
            .update(txn)
            .await
            .map_err(|e| format!("Failed to refresh batch closure summary: {}", e))?;
    }
    Ok(())
}

/// Reverses a stock return: removes the ledger entries, inventory movement and
/// row, takes the quantity back out of inventory and the restored lot, and
/// refreshes the batch closure summary.
pub async fn delete_stock_return_handler(
    State(db): State<DatabaseConnection>,
    Path(return_id): Path<i32>,
    Extension(sub): Extension<String>,
) -> impl IntoResponse {
    let actor_id = match sub.parse::<i32>() {
        Ok(id) => id,
        Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
    };
    match db.begin().await {
        Ok(txn) => {
            let result = process_delete_stock_return(return_id, actor_id, &txn).await;

            match result {
                Ok(msg) => {
                    if let Err(e) = txn.commit().await {
                        eprintln!("Transaction commit failed: {}", e);
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    }
                    (StatusCode::OK, Json(ResponseMessage { message: msg })).into_response()
                }
                Err(e) => {
                    eprintln!("Transaction failed: {}", e);
                    (
                        StatusCode::BAD_REQUEST,
                        Json(ResponseMessage { message: e }),
                    )
                        .into_response()
                }
            }
        }
        Err(e) => {
            eprintln!("Failed to start transaction: {}", e);
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn process_delete_stock_return(
    return_id: i32,
    actor_id: i32,
    txn: &DatabaseTransaction,
) -> Result<String, String> {
    // 1. Read relationships unlocked to learn the batch/ownership, then lock
    // in deterministic order: batch -> stock_return -> allocation_line ->
    // inventory -> lot, re-reading the return under lock.
    let initial_return = stock_returns::Entity::find_by_id(return_id)
        .one(txn)
        .await
        .map_err(|e| format!("Failed to fetch stock return: {}", e))?
        .ok_or_else(|| format!("Stock return {} not found", return_id))?;

    let initial_line =
        batch_allocation_lines::Entity::find_by_id(initial_return.allocation_line_id)
            .one(txn)
            .await
            .map_err(|e| format!("Failed to fetch allocation line: {}", e))?
            .ok_or_else(|| {
                format!(
                    "Allocation line {} not found",
                    initial_return.allocation_line_id
                )
            })?;

    let allocation = batch_allocations::Entity::find_by_id(initial_line.allocation_id)
        .one(txn)
        .await
        .map_err(|e| format!("Failed to fetch allocation: {}", e))?
        .ok_or_else(|| format!("Allocation {} not found", initial_line.allocation_id))?;

    let requirement = entity::batch_requirements::Entity::find()
        .filter(entity::batch_requirements::Column::RequirementId.eq(allocation.requirement_id))
        .one(txn)
        .await
        .map_err(|e| format!("Failed to fetch requirement: {}", e))?
        .ok_or_else(|| {
            format!(
                "Requirement not found for allocation {}",
                allocation.allocation_id
            )
        })?;

    let owning_batch_id = requirement.batch_id;
    if let Some(line_batch_id) = initial_line.batch_id {
        if line_batch_id != owning_batch_id {
            return Err(format!(
                "Allocation line {} batch {} disagrees with requirement batch {}",
                initial_line.allocation_line_id, line_batch_id, owning_batch_id
            ));
        }
    }
    if initial_return.batch_id != owning_batch_id {
        return Err(format!(
            "Stock return {} batch {} disagrees with requirement batch {}",
            return_id, initial_return.batch_id, owning_batch_id
        ));
    }

    let item_code = requirement.item_code.clone();
    let item = items::Entity::find_by_id(item_code.clone())
        .one(txn)
        .await
        .map_err(|e| format!("Failed to fetch item: {}", e))?
        .ok_or_else(|| format!("Item {} not found", item_code))?;
    let is_chicks = item.item_category == ItemCategory::Chicks;

    if is_chicks {
        lock_reconciled_batch(txn, owning_batch_id)
            .await
            .map_err(|e| e.to_string())?;
    } else {
        lock_batch_row(txn, owning_batch_id)
            .await
            .map_err(|e| e.to_string())?;
    }

    // Re-read the return under row lock so two concurrent deletions cannot both
    // reverse the same return.
    let return_query = stock_returns::Entity::find_by_id(return_id);
    let stock_return = if txn.get_database_backend() == DbBackend::Postgres {
        return_query.lock_exclusive().one(txn).await
    } else {
        return_query.one(txn).await
    }
    .map_err(|e| format!("Failed to lock stock return: {}", e))?
    .ok_or_else(|| format!("Stock return {} not found", return_id))?;
    if stock_return.batch_id != owning_batch_id {
        return Err(format!(
            "Stock return {} batch changed while deleting",
            return_id
        ));
    }

    let line_query = batch_allocation_lines::Entity::find_by_id(stock_return.allocation_line_id);
    let allocation_line = if txn.get_database_backend() == DbBackend::Postgres {
        line_query.lock_exclusive().one(txn).await
    } else {
        line_query.one(txn).await
    }
    .map_err(|e| format!("Failed to lock allocation line: {}", e))?
    .ok_or_else(|| {
        format!(
            "Allocation line {} not found",
            stock_return.allocation_line_id
        )
    })?;
    if allocation_line.allocation_id != allocation.allocation_id {
        return Err("Allocation line changed while deleting stock return".to_string());
    }
    if let Some(line_batch_id) = allocation_line.batch_id {
        if line_batch_id != owning_batch_id {
            return Err(format!(
                "Allocation line {} batch {} disagrees with requirement batch {}",
                allocation_line.allocation_line_id, line_batch_id, owning_batch_id
            ));
        }
    }

    // 3. Lock the shared inventory row and take the returned quantity back out.
    let inv = lock_inventory_row(txn, &item_code)
        .await
        .map_err(|e| e.to_string())?;
    let current = inv.current_qty;
    if current < stock_return.return_qty {
        return Err(format!(
            "Inventory for {} has only {} but reversing return {} needs {}",
            item_code, current, return_id, stock_return.return_qty
        ));
    }
    let mut active_inv: inventory::ActiveModel = inv.into();
    active_inv.current_qty = Set(current - stock_return.return_qty);
    active_inv.last_updated = Set(chrono::Utc::now().into());
    active_inv
        .update(txn)
        .await
        .map_err(|e| format!("Failed to update inventory: {}", e))?;

    // 4. Remove the movement logged for this return
    inventory_movements::Entity::delete_many()
        .filter(inventory_movements::Column::ReferenceId.eq(Some(return_id)))
        .filter(inventory_movements::Column::MovementType.eq(MovementType::Adjustment))
        .filter(inventory_movements::Column::ItemCode.eq(item_code.clone()))
        .exec(txn)
        .await
        .map_err(|e| format!("Failed to delete inventory movement: {}", e))?;

    // 5. Lock the lot and take the quantity back out of it.
    let receipt = lock_stock_receipt_row(txn, allocation_line.lot_id)
        .await
        .map_err(|e| e.to_string())?;
    let remaining_before = receipt.remaining_qty;
    if remaining_before < stock_return.return_qty {
        return Err(format!(
            "Lot {} has only {} remaining but reversing return {} needs {}",
            allocation_line.lot_id, remaining_before, return_id, stock_return.return_qty
        ));
    }
    let mut receipt_active: stock_receipts::ActiveModel = receipt.into();
    receipt_active.remaining_qty = Set(remaining_before - stock_return.return_qty);
    receipt_active
        .update(txn)
        .await
        .map_err(|e| format!("Failed to update stock receipt: {}", e))?;

    // 6. Restore the batch birds exactly once when this return had a ledger
    // movement. Legacy returns that predate reconciliation are already inside
    // the verified opening count and are deliberately not adjusted again.
    if is_chicks {
        reverse_if_ledgered(
            txn,
            owning_batch_id,
            "stock_returns",
            return_id,
            Some(actor_id),
            chrono::Utc::now().date_naive(),
            format!("Reversal of chicks stock return #{}", return_id),
        )
        .await
        .map_err(|e| e.to_string())?;
    }

    // Lock accounts after inventory and lots, matching creation. Reverse the ledger entries posted for this return
    let mut entries = ledger_entries::Entity::find()
        .filter(ledger_entries::Column::ReferenceTable.eq(Some("stock_returns".to_string())))
        .filter(ledger_entries::Column::ReferenceId.eq(Some(return_id)))
        .all(txn)
        .await
        .map_err(|e| format!("Failed to fetch ledger entries: {}", e))?;

    entries.sort_by_key(|entry| entry.account_id);
    for entry in entries.iter() {
        if let Some(debit) = entry.debit {
            // reverse a previous debit by treating it as a credit
            update_account_balance(txn, entry.account_id, Some(debit), false)
                .await
                .map_err(|_| "Failed to reverse ledger debit balance".to_string())?;
        }
        if let Some(credit) = entry.credit {
            // reverse a previous credit by treating it as a debit
            update_account_balance(txn, entry.account_id, Some(credit), true)
                .await
                .map_err(|_| "Failed to reverse ledger credit balance".to_string())?;
        }
    }

    ledger_entries::Entity::delete_many()
        .filter(ledger_entries::Column::ReferenceTable.eq(Some("stock_returns".to_string())))
        .filter(ledger_entries::Column::ReferenceId.eq(Some(return_id)))
        .exec(txn)
        .await
        .map_err(|e| format!("Failed to delete ledger entries: {}", e))?;

    // 7. Delete the return record
    stock_returns::Entity::delete_by_id(return_id)
        .exec(txn)
        .await
        .map_err(|e| format!("Failed to delete stock return: {}", e))?;

    // 8. Keep the batch closure summary in step with the reversal
    refresh_batch_closure_summary(owning_batch_id, txn).await?;

    Ok(format!(
        "Stock return {} reversed successfully. Inventory, lot, ledger and batch summary restored.",
        return_id
    ))
}
