//! Authoritative batch bird-stock ledger.
//!
//! `batches.current_bird_count` is the single source of truth for live birds
//! on hand in a batch. Every change goes through one shared path:
//!
//! 1. reject non-whole, zero, negative, or overflowing quantities;
//! 2. take/verify the batch row in the caller's transaction;
//! 3. atomically guard `current_bird_count + delta >= 0` (and the matching
//!    `initial_bird_count` change for placements/returns);
//! 4. append one signed whole-bird movement row carrying actor + typed source.
//!
//! The movement table is append-only (unique source key + database trigger).
//! Reversals append an opposite movement once; deleting a legacy source that
//! predates the ledger is a deliberate no-op on stock because its effect is
//! already part of the batch's verified opening reconciliation.

use chrono::{NaiveDate, Utc};
use entity::{batch_bird_movements, batch_closure_summary, batches, inventory, stock_receipts};
use num_traits::ToPrimitive;
use sea_orm::prelude::Decimal;
use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, DatabaseTransaction, DbBackend, EntityTrait,
    QueryFilter, QuerySelect, Set,
};
use std::fmt;

pub const OPENING_MOVEMENT: &str = "opening";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BirdMovementKind {
    Initial,
    ChickAllocation,
    Addition,
    Mortality,
    Sale,
    SaleReversal,
    StockReturn,
    StockReturnReversal,
    AdditionReversal,
    MortalityReversal,
}

impl BirdMovementKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            BirdMovementKind::Initial => "initial",
            BirdMovementKind::ChickAllocation => "chick_allocation",
            BirdMovementKind::Addition => "addition",
            BirdMovementKind::Mortality => "mortality",
            BirdMovementKind::Sale => "sale",
            BirdMovementKind::SaleReversal => "sale_reversal",
            BirdMovementKind::StockReturn => "stock_return",
            BirdMovementKind::StockReturnReversal => "stock_return_reversal",
            BirdMovementKind::AdditionReversal => "addition_reversal",
            BirdMovementKind::MortalityReversal => "mortality_reversal",
        }
    }

    /// Whether this movement also changes the batch's placement/initial count,
    /// and in which direction relative to `delta`.
    fn initial_delta(&self, delta: i32) -> i32 {
        match self {
            BirdMovementKind::ChickAllocation
            | BirdMovementKind::StockReturn
            | BirdMovementKind::StockReturnReversal => delta,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BirdLedgerError {
    BatchNotFound(i32),
    Unreconciled(i32),
    InvalidQuantity(String),
    InsufficientStock {
        batch_id: i32,
        requested: i32,
        available: i32,
    },
    Overflow {
        batch_id: i32,
    },
    DuplicateSource {
        source_table: String,
        source_id: i32,
        movement_type: String,
    },
    AlreadyReversed {
        source_table: String,
        source_id: i32,
    },
    Db(String),
}

impl fmt::Display for BirdLedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BirdLedgerError::BatchNotFound(id) => write!(f, "Batch {} not found", id),
            BirdLedgerError::Unreconciled(id) => write!(
                f,
                "Batch {} bird ledger is not reconciled; complete the opening reconciliation before changing birds",
                id
            ),
            BirdLedgerError::InvalidQuantity(msg) => write!(f, "{}", msg),
            BirdLedgerError::InsufficientStock {
                batch_id,
                requested,
                available,
            } => write!(
                f,
                "Insufficient birds in batch {}: requested {}, available {}",
                batch_id, requested, available
            ),
            BirdLedgerError::Overflow { batch_id } => {
                write!(f, "Bird count overflow for batch {}", batch_id)
            }
            BirdLedgerError::DuplicateSource {
                source_table,
                source_id,
                movement_type,
            } => write!(
                f,
                "Bird movement {} for {} #{} was already recorded",
                movement_type, source_table, source_id
            ),
            BirdLedgerError::AlreadyReversed {
                source_table,
                source_id,
            } => write!(
                f,
                "Bird movement for {} #{} has already been reversed",
                source_table, source_id
            ),
            BirdLedgerError::Db(msg) => write!(f, "Bird ledger database error: {}", msg),
        }
    }
}

impl std::error::Error for BirdLedgerError {}

/// Rejects negative, fractional and overflowing whole-bird counts.
pub fn whole_nonnegative_i32(value: Decimal, field: &str) -> Result<i32, BirdLedgerError> {
    if value < Decimal::ZERO {
        return Err(BirdLedgerError::InvalidQuantity(format!(
            "{} must not be negative",
            field
        )));
    }
    if value.fract() != Decimal::ZERO {
        return Err(BirdLedgerError::InvalidQuantity(format!(
            "{} must be a whole number of birds (got {})",
            field, value
        )));
    }
    value.to_i32().ok_or_else(|| {
        BirdLedgerError::InvalidQuantity(format!("{} exceeds the supported bird count", field))
    })
}

/// Rejects zero, negative, fractional and overflowing bird quantities.
pub fn whole_positive_i32(value: Decimal, field: &str) -> Result<i32, BirdLedgerError> {
    let whole = whole_nonnegative_i32(value, field)?;
    if whole <= 0 {
        return Err(BirdLedgerError::InvalidQuantity(format!(
            "{} must be greater than zero",
            field
        )));
    }
    Ok(whole)
}

/// Locks a batch row for the remainder of the transaction on PostgreSQL.
/// SQLite tests serialise writes already, so the conditional UPDATE below is
/// still the hard guard there.
pub async fn lock_batch_row(
    txn: &DatabaseTransaction,
    batch_id: i32,
) -> Result<batches::Model, BirdLedgerError> {
    let query = batches::Entity::find_by_id(batch_id);
    let row = if txn.get_database_backend() == DbBackend::Postgres {
        query
            .lock_exclusive()
            .one(txn)
            .await
            .map_err(|e| BirdLedgerError::Db(e.to_string()))?
    } else {
        query
            .one(txn)
            .await
            .map_err(|e| BirdLedgerError::Db(e.to_string()))?
    };
    row.ok_or(BirdLedgerError::BatchNotFound(batch_id))
}

pub fn require_reconciled(batch: &batches::Model) -> Result<(), BirdLedgerError> {
    if batch.bird_ledger_reconciled_at.is_none() || batch.bird_ledger_opening_count.is_none() {
        return Err(BirdLedgerError::Unreconciled(batch.batch_id));
    }
    Ok(())
}

/// Lock the batch and refuse mutations until an explicit opening
/// reconciliation has been recorded. Call this at the start of any
/// transaction that also touches inventory/lots/ledger rows so lock order is
/// consistently batch -> child rows.
pub async fn lock_reconciled_batch(
    txn: &DatabaseTransaction,
    batch_id: i32,
) -> Result<batches::Model, BirdLedgerError> {
    let batch = lock_batch_row(txn, batch_id).await?;
    require_reconciled(&batch)?;
    Ok(batch)
}

/// Lock an inventory row (PostgreSQL) so concurrent allocations/returns for
/// different batches using the same item serialise deterministically.
pub async fn lock_inventory_row(
    txn: &DatabaseTransaction,
    item_code: &str,
) -> Result<inventory::Model, BirdLedgerError> {
    let query = inventory::Entity::find_by_id(item_code.to_string());
    let row = if txn.get_database_backend() == DbBackend::Postgres {
        query
            .lock_exclusive()
            .one(txn)
            .await
            .map_err(|e| BirdLedgerError::Db(e.to_string()))?
    } else {
        query
            .one(txn)
            .await
            .map_err(|e| BirdLedgerError::Db(e.to_string()))?
    };
    row.ok_or_else(|| BirdLedgerError::Db(format!("No inventory record for item {}", item_code)))
}

/// Lock a stock-receipt lot row (PostgreSQL) before relieving or restoring it.
pub async fn lock_stock_receipt_row(
    txn: &DatabaseTransaction,
    lot_id: i32,
) -> Result<stock_receipts::Model, BirdLedgerError> {
    let query = stock_receipts::Entity::find_by_id(lot_id);
    let row = if txn.get_database_backend() == DbBackend::Postgres {
        query
            .lock_exclusive()
            .one(txn)
            .await
            .map_err(|e| BirdLedgerError::Db(e.to_string()))?
    } else {
        query
            .one(txn)
            .await
            .map_err(|e| BirdLedgerError::Db(e.to_string()))?
    };
    row.ok_or_else(|| BirdLedgerError::Db(format!("Lot {} not found", lot_id)))
}

pub struct BirdMovementInput<'a> {
    pub batch_id: i32,
    pub kind: BirdMovementKind,
    pub delta: i32,
    pub movement_date: NaiveDate,
    pub actor_id: Option<i32>,
    pub source_table: &'a str,
    pub source_id: i32,
    pub reverses_movement_id: Option<i32>,
    pub notes: String,
}

async fn find_movement(
    txn: &DatabaseTransaction,
    source_table: &str,
    source_id: i32,
    movement_type: &str,
) -> Result<Option<batch_bird_movements::Model>, BirdLedgerError> {
    batch_bird_movements::Entity::find()
        .filter(batch_bird_movements::Column::SourceTable.eq(source_table))
        .filter(batch_bird_movements::Column::SourceId.eq(source_id))
        .filter(batch_bird_movements::Column::MovementType.eq(movement_type))
        .one(txn)
        .await
        .map_err(|e| BirdLedgerError::Db(e.to_string()))
}

/// Append one movement and atomically update the authoritative batch balance.
pub async fn apply_bird_movement(
    txn: &DatabaseTransaction,
    input: BirdMovementInput<'_>,
) -> Result<batch_bird_movements::Model, BirdLedgerError> {
    if input.delta == 0 {
        return Err(BirdLedgerError::InvalidQuantity(
            "Bird movement quantity must not be zero".to_string(),
        ));
    }
    if input.delta.checked_abs().is_none() {
        return Err(BirdLedgerError::InvalidQuantity(
            "Bird movement quantity is out of range".to_string(),
        ));
    }

    let movement_type = input.kind.as_str();

    // Friendly duplicate check; the unique (source_table, source_id,
    // movement_type) index is the concurrency backstop.
    if find_movement(txn, input.source_table, input.source_id, movement_type)
        .await?
        .is_some()
    {
        return Err(BirdLedgerError::DuplicateSource {
            source_table: input.source_table.to_string(),
            source_id: input.source_id,
            movement_type: movement_type.to_string(),
        });
    }

    let initial_delta = input.kind.initial_delta(input.delta);

    let batch = lock_batch_row(txn, input.batch_id).await?;
    require_reconciled(&batch)?;

    if initial_delta < 0 && batch.initial_bird_count < -initial_delta {
        return Err(BirdLedgerError::InvalidQuantity(format!(
            "Batch {} cannot reduce initial bird count by {} (currently {})",
            batch.batch_id, -initial_delta, batch.initial_bird_count
        )));
    }

    // Atomic conditional guard: even if a caller skipped the read lock, the
    // UPDATE itself refuses negative stock, overflow and unreconciled batches.
    let mut update = batches::Entity::update_many()
        .col_expr(
            batches::Column::CurrentBirdCount,
            Expr::col(batches::Column::CurrentBirdCount).add(input.delta),
        )
        .filter(batches::Column::BatchId.eq(input.batch_id))
        .filter(batches::Column::BirdLedgerReconciledAt.is_not_null())
        .filter(batches::Column::BirdLedgerOpeningCount.is_not_null());

    if input.delta < 0 {
        update = update.filter(batches::Column::CurrentBirdCount.gte(-input.delta));
    } else {
        update = update
            .filter(batches::Column::CurrentBirdCount.lte(i32::MAX.saturating_sub(input.delta)));
    }

    if initial_delta != 0 {
        update = update.col_expr(
            batches::Column::InitialBirdCount,
            Expr::col(batches::Column::InitialBirdCount).add(initial_delta),
        );
        if initial_delta < 0 {
            update = update.filter(batches::Column::InitialBirdCount.gte(-initial_delta));
        } else {
            update = update.filter(
                batches::Column::InitialBirdCount.lte(i32::MAX.saturating_sub(initial_delta)),
            );
        }
    }

    let affected = update
        .exec(txn)
        .await
        .map_err(|e| BirdLedgerError::Db(e.to_string()))?
        .rows_affected;

    if affected != 1 {
        // Diagnose the guard failure without having changed anything.
        let current = lock_batch_row(txn, input.batch_id).await?;
        require_reconciled(&current)?;
        if input.delta < 0 {
            return Err(BirdLedgerError::InsufficientStock {
                batch_id: input.batch_id,
                requested: -input.delta,
                available: current.current_bird_count,
            });
        }
        return Err(BirdLedgerError::Overflow {
            batch_id: input.batch_id,
        });
    }

    let updated = batches::Entity::find_by_id(input.batch_id)
        .one(txn)
        .await
        .map_err(|e| BirdLedgerError::Db(e.to_string()))?
        .ok_or(BirdLedgerError::BatchNotFound(input.batch_id))?;

    let movement = batch_bird_movements::ActiveModel {
        movement_id: Default::default(),
        batch_id: Set(input.batch_id),
        movement_type: Set(movement_type.to_string()),
        qty_change: Set(input.delta),
        balance_after: Set(updated.current_bird_count),
        movement_date: Set(input.movement_date),
        actor_id: Set(input.actor_id),
        source_table: Set(input.source_table.to_string()),
        source_id: Set(input.source_id),
        reverses_movement_id: Set(input.reverses_movement_id),
        notes: Set(input.notes),
        created_at: Set(Utc::now().into()),
    };

    let movement = movement
        .insert(txn)
        .await
        .map_err(|e| BirdLedgerError::Db(e.to_string()))?;

    // Any movement can change summary stock (including manual additions and
    // mortality); keep an existing closure summary in lock-step with the live
    // batch counts inside the same transaction.
    if let Some(summary) = batch_closure_summary::Entity::find()
        .filter(batch_closure_summary::Column::BatchId.eq(input.batch_id))
        .one(txn)
        .await
        .map_err(|e| BirdLedgerError::Db(e.to_string()))?
    {
        let mut active: batch_closure_summary::ActiveModel = summary.into();
        active.initial_chicken_count = Set(updated.initial_bird_count);
        active.available_chicken_count = Set(updated.current_bird_count);
        active
            .update(txn)
            .await
            .map_err(|e| BirdLedgerError::Db(e.to_string()))?;
    }

    Ok(movement)
}

/// Result of trying to reverse a source entity's movement.
pub enum ReversalOutcome {
    Reversed(Vec<batch_bird_movements::Model>),
    NotLedgered,
}

/// Reverse every movement recorded for `(source_table, source_id)` at most once.
///
/// A source that predates the ledger has no movement row: reversing it is a
/// deliberate no-op on stock (its effect is already inside the verified
/// opening count), preventing a double adjustment. When one source has both an
/// addition and a mortality (or equal values), both movements are reversed in
/// reverse application order in the same transaction.
pub async fn reverse_source_movement(
    txn: &DatabaseTransaction,
    batch_id: i32,
    source_table: &str,
    source_id: i32,
    actor_id: Option<i32>,
    movement_date: NaiveDate,
    notes: String,
) -> Result<ReversalOutcome, BirdLedgerError> {
    let movements = batch_bird_movements::Entity::find()
        .filter(batch_bird_movements::Column::BatchId.eq(batch_id))
        .filter(batch_bird_movements::Column::SourceTable.eq(source_table))
        .filter(batch_bird_movements::Column::SourceId.eq(source_id))
        .all(txn)
        .await
        .map_err(|e| BirdLedgerError::Db(e.to_string()))?;

    let mut originals: Vec<batch_bird_movements::Model> = movements
        .iter()
        .filter(|m| m.movement_type != OPENING_MOVEMENT && m.reverses_movement_id.is_none())
        .cloned()
        .collect();
    if originals.is_empty() {
        return Ok(ReversalOutcome::NotLedgered);
    }
    originals.sort_by_key(|m| m.movement_id);

    let original_ids: std::collections::HashSet<i32> =
        originals.iter().map(|m| m.movement_id).collect();
    if movements.iter().any(|m| {
        m.reverses_movement_id
            .map(|id| original_ids.contains(&id))
            .unwrap_or(false)
    }) {
        return Err(BirdLedgerError::AlreadyReversed {
            source_table: source_table.to_string(),
            source_id,
        });
    }

    let mut reversed = Vec::with_capacity(originals.len());
    // Reverse in reverse application order so paired addition/mortality on the
    // same record always remains valid even if the live balance is tight.
    for original in originals.iter().rev() {
        let kind = match original.movement_type.as_str() {
            "sale" => BirdMovementKind::SaleReversal,
            "stock_return" => BirdMovementKind::StockReturnReversal,
            "addition" => BirdMovementKind::AdditionReversal,
            "mortality" => BirdMovementKind::MortalityReversal,
            other => {
                return Err(BirdLedgerError::InvalidQuantity(format!(
                    "Movement type '{}' cannot be reversed",
                    other
                )))
            }
        };

        let delta = original
            .qty_change
            .checked_neg()
            .ok_or(BirdLedgerError::InvalidQuantity(
                "Reversal quantity is out of range".to_string(),
            ))?;

        let movement = apply_bird_movement(
            txn,
            BirdMovementInput {
                batch_id,
                kind,
                delta,
                movement_date,
                actor_id,
                source_table,
                source_id,
                reverses_movement_id: Some(original.movement_id),
                notes: notes.clone(),
            },
        )
        .await?;
        reversed.push(movement);
    }

    Ok(ReversalOutcome::Reversed(reversed))
}

/// Convenience wrapper used by callers that only care whether stock changed.
pub async fn reverse_if_ledgered(
    txn: &DatabaseTransaction,
    batch_id: i32,
    source_table: &str,
    source_id: i32,
    actor_id: Option<i32>,
    movement_date: NaiveDate,
    notes: String,
) -> Result<bool, BirdLedgerError> {
    match reverse_source_movement(
        txn,
        batch_id,
        source_table,
        source_id,
        actor_id,
        movement_date,
        notes,
    )
    .await?
    {
        ReversalOutcome::Reversed(rows) => Ok(!rows.is_empty()),
        ReversalOutcome::NotLedgered => Ok(false),
    }
}

pub async fn get_batch_bird_movements_handler(
    axum::extract::State(db): axum::extract::State<sea_orm::DatabaseConnection>,
    axum::extract::Path(batch_id): axum::extract::Path<i32>,
) -> Result<axum::Json<Vec<batch_bird_movements::Model>>, axum::http::StatusCode> {
    use sea_orm::QueryOrder;
    let rows = batch_bird_movements::Entity::find()
        .filter(batch_bird_movements::Column::BatchId.eq(batch_id))
        .order_by_asc(batch_bird_movements::Column::MovementId)
        .all(&db)
        .await
        .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(axum::Json(rows))
}

pub async fn get_all_batch_bird_movements_handler(
    axum::extract::State(db): axum::extract::State<sea_orm::DatabaseConnection>,
) -> Result<axum::Json<Vec<batch_bird_movements::Model>>, axum::http::StatusCode> {
    use sea_orm::QueryOrder;
    let rows = batch_bird_movements::Entity::find()
        .order_by_asc(batch_bird_movements::Column::MovementId)
        .all(&db)
        .await
        .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(axum::Json(rows))
}
