use crate::models::CreatePurchase;
use axum::{
    extract::{Path, State},
    Json,
};
use chrono::Utc;
use entity::sea_orm_active_enums::MovementType;
use entity::sea_orm_active_enums::PaymentType;
use entity::{
    inventory, inventory_movements, ledger_accounts, ledger_entries, purchases, stock_receipts,
};
use reqwest::StatusCode;
use sea_orm::ActiveModelTrait;
use sea_orm::ColumnTrait;
use sea_orm::EntityTrait;
use sea_orm::TransactionTrait;
use sea_orm::{prelude::Decimal, DbBackend, QueryFilter, Statement};
use sea_orm::{ActiveValue::Set, DatabaseConnection};
use uuid::Uuid;

pub(crate) struct PurchaseLineData {
    pub item_code: String,
    pub quantity: Decimal,
    pub cost_per_unit: Decimal,
    pub purchase_date: chrono::NaiveDate,
    pub supplier_id: i32,
    pub supplier: Option<String>,
    pub created_by: i32,
    pub inventory_account_id: i32,
    pub payment_account_id: i32,
    pub payment_type: PaymentType,
}

pub async fn create_purchase(
    State(db): State<DatabaseConnection>,
    Json(payload): Json<CreatePurchase>,
) -> Result<Json<purchases::Model>, StatusCode> {
    if [payload.inventory_account_id, payload.payment_account_id]
        .contains(&crate::consts::CUSTOMER_ADVANCES_ACCOUNT_ID)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let txn = db
        .begin()
        .await
        .map_err(internal_error("begin transaction"))?;

    let line = PurchaseLineData {
        item_code: payload.item_code,
        quantity: payload.quantity,
        cost_per_unit: payload.cost_per_unit,
        purchase_date: payload.purchase_date,
        supplier_id: payload.supplier_id,
        supplier: payload.supplier,
        created_by: payload.created_by.unwrap_or_default(),
        inventory_account_id: payload.inventory_account_id,
        payment_account_id: payload.payment_account_id,
        payment_type: payload.payment_type.clone(),
    };

    let purchase = insert_purchase_line(&txn, &line, None).await?;

    txn.commit()
        .await
        .map_err(internal_error("commit transaction"))?;

    Ok(Json(purchase))
}

/// Inserts a single purchase line and all of its side effects (stock receipt,
/// inventory, inventory movement, ledger entries) within a transaction.
pub(crate) async fn insert_purchase_line<C: TransactionTrait + sea_orm::ConnectionTrait>(
    txn: &C,
    data: &PurchaseLineData,
    purchase_order_id: Option<i32>,
) -> Result<purchases::Model, StatusCode> {
    // 1. Insert purchase
    let purchase = insert_purchase(txn, data, purchase_order_id).await?;

    // 2. Insert stock receipt
    insert_stock_receipt(txn, data, purchase.purchase_id).await?;

    // 3. Update or create inventory
    upsert_inventory(txn, data).await?;

    // 4. Insert inventory movement
    insert_inventory_movement(txn, data, purchase.purchase_id).await?;

    // 5. Insert ledger entries
    insert_ledger_entries(txn, data, &purchase).await?;

    Ok(purchase)
}

async fn insert_purchase<C: TransactionTrait + sea_orm::ConnectionTrait>(
    txn: &C,
    data: &PurchaseLineData,
    purchase_order_id: Option<i32>,
) -> Result<purchases::Model, StatusCode> {
    let computed_total_cost = Some(data.cost_per_unit * data.quantity);
    let new_purchase = purchases::ActiveModel {
        item_code: Set(data.item_code.clone()),
        cost_per_unit: Set(data.cost_per_unit),
        total_cost: Set(computed_total_cost),
        quantity: Set(data.quantity),
        purchase_date: Set(data.purchase_date),
        supplier_id: Set(data.supplier_id),
        created_by: Set(Some(data.created_by)),
        payment_type: Set(Some(data.payment_type.clone())),
        purchase_order_id: Set(purchase_order_id),
        ..Default::default()
    };

    new_purchase
        .insert(txn)
        .await
        .map_err(internal_error("insert purchase"))
}

async fn insert_stock_receipt<C: TransactionTrait + sea_orm::ConnectionTrait>(
    txn: &C,
    data: &PurchaseLineData,
    purchase_id: i32,
) -> Result<(), StatusCode> {
    let new_receipt = stock_receipts::ActiveModel {
        purchase_id: Set(Some(purchase_id)),
        item_code: Set(data.item_code.clone()),
        received_qty: Set(data.quantity),
        remaining_qty: Set(data.quantity),
        unit_cost: Set(data.cost_per_unit),
        received_date: Set(data.purchase_date),
        supplier: Set(data.supplier.clone()),
        ..Default::default()
    };

    new_receipt
        .insert(txn)
        .await
        .map_err(internal_error("insert stock_receipt"))?;
    Ok(())
}

async fn upsert_inventory<C: TransactionTrait + sea_orm::ConnectionTrait>(
    txn: &C,
    data: &PurchaseLineData,
) -> Result<(), StatusCode> {
    if let Some(inv) = inventory::Entity::find_by_id(data.item_code.clone())
        .one(txn)
        .await
        .map_err(internal_error("fetch inventory"))?
    {
        let mut active_inv: inventory::ActiveModel = inv.into();
        active_inv.current_qty = Set(active_inv.current_qty.take().unwrap_or_default() + data.quantity);
        active_inv.last_updated = Set(Utc::now().into());
        active_inv
            .update(txn)
            .await
            .map_err(internal_error("update inventory"))?;
    } else {
        let new_inv = inventory::ActiveModel {
            item_code: Set(data.item_code.clone()),
            current_qty: Set(data.quantity),
            last_updated: Set(Utc::now().into()),
        };
        new_inv
            .insert(txn)
            .await
            .map_err(internal_error("insert inventory"))?;
    }
    Ok(())
}

async fn insert_inventory_movement<C: TransactionTrait + sea_orm::ConnectionTrait>(
    txn: &C,
    data: &PurchaseLineData,
    purchase_id: i32,
) -> Result<(), StatusCode> {
    let movement = inventory_movements::ActiveModel {
        item_code: Set(data.item_code.clone()),
        movement_type: Set(MovementType::Purchase),
        qty_change: Set(data.quantity),
        reference_id: Set(Some(purchase_id)),
        ..Default::default()
    };

    movement
        .insert(txn)
        .await
        .map_err(internal_error("insert inventory movement"))?;
    Ok(())
}

async fn insert_ledger_entries<C: TransactionTrait + sea_orm::ConnectionTrait>(
    txn: &C,
    data: &PurchaseLineData,
    purchase: &purchases::Model,
) -> Result<(), StatusCode> {
    let total_cost = purchase.total_cost;
    let txn_group_id = Uuid::new_v4();

    let inventory_account_id = data.inventory_account_id;
    let payment_account_id = data.payment_account_id;

    // Debit entry → Inventory (Asset)
    let debit_entry = ledger_entries::ActiveModel {
        account_id: Set(inventory_account_id),
        debit: Set(total_cost),
        credit: Set(None),
        txn_date: Set(purchase.purchase_date),
        reference_table: Set(Some("purchases".into())),
        reference_id: Set(Some(purchase.purchase_id)),
        narration: Set(Some(format!(
            "Purchase of {} (item {})",
            data.quantity, data.item_code
        ))),
        txn_group_id: Set(txn_group_id),
        created_at: Set(Utc::now().into()),
        created_by: Set(Some(data.created_by)),
        ..Default::default()
    };

    debit_entry
        .insert(txn)
        .await
        .map_err(internal_error("insert ledger debit"))?;

    // Credit entry → Cash or Payables
    let credit_entry = ledger_entries::ActiveModel {
        account_id: Set(payment_account_id),
        debit: Set(None),
        credit: Set(total_cost),
        txn_date: Set(purchase.purchase_date),
        reference_table: Set(Some("purchases".into())),
        reference_id: Set(Some(purchase.purchase_id)),
        narration: Set(Some(format!(
            "Payment for purchase of {} (item {})",
            data.quantity, data.item_code
        ))),
        txn_group_id: Set(txn_group_id),
        created_at: Set(Utc::now().into()),
        created_by: Set(Some(data.created_by)),
        ..Default::default()
    };

    credit_entry
        .insert(txn)
        .await
        .map_err(internal_error("insert ledger credit"))?;

    // Look for a better way to do this
    update_account_balance(txn, inventory_account_id, total_cost, true).await?;
    update_account_balance(txn, payment_account_id, total_cost, false).await?;

    Ok(())
}

/// Apply several balance changes in ascending account-id order so concurrent
/// postings that touch the same accounts cannot form a lock cycle.
pub(crate) async fn update_account_balances<C: TransactionTrait + sea_orm::ConnectionTrait>(
    txn: &C,
    mut updates: Vec<(i32, Decimal, bool)>,
) -> Result<(), StatusCode> {
    updates.sort_by_key(|(account_id, _, _)| *account_id);
    for (account_id, amount, is_debit) in updates {
        update_account_balance(txn, account_id, Some(amount), is_debit).await?;
    }
    Ok(())
}

pub async fn update_account_balance<C: TransactionTrait + sea_orm::ConnectionTrait>(
    txn: &C,
    account_id: i32,
    amount: Option<Decimal>,
    is_debit: bool, // true = debit, false = credit
) -> Result<(), StatusCode> {
    use entity::sea_orm_active_enums::LedgerAccountType;

    // Plain read: the write below is a single atomic increment. Avoid SELECT
    // FOR UPDATE here because journal inserts hold FK KEY SHARE locks on this
    // row; upgrading that lock in two transactions can deadlock. An UPDATE of
    // non-key columns takes FOR NO KEY UPDATE, which is compatible with KEY SHARE.
    let account = ledger_accounts::Entity::find_by_id(account_id)
        .one(txn)
        .await
        .map_err(internal_error("fetch ledger account"))?
        .ok_or(StatusCode::BAD_REQUEST)?;

    if account_id == crate::consts::CUSTOMER_ADVANCES_ACCOUNT_ID
        && (account.account_type != LedgerAccountType::Liability
            || account.name != "Customer Advances")
    {
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let amount = amount.unwrap_or_default();
    let signed_delta = match account.account_type {
        LedgerAccountType::Asset | LedgerAccountType::Expense => {
            if is_debit {
                amount
            } else {
                -amount
            }
        }
        LedgerAccountType::Liability | LedgerAccountType::Equity | LedgerAccountType::Revenue => {
            if is_debit {
                -amount
            } else {
                amount
            }
        }
    };

    let backend = txn.get_database_backend();
    // Reject an overdrawn pooled liability in the atomic increment. Individual
    // opening credits still need reconciliation before enabling writes.
    let guard_advance = account_id == crate::consts::CUSTOMER_ADVANCES_ACCOUNT_ID;
    let sql = match backend {
        DbBackend::Postgres if guard_advance => {
            "UPDATE ledger_accounts SET current_balance = current_balance + $1
             WHERE account_id = $2 AND current_balance + $1 >= 0"
        }
        DbBackend::Sqlite if guard_advance => {
            "UPDATE ledger_accounts SET current_balance = current_balance + ?1
             WHERE account_id = ?2 AND ROUND(current_balance + ?1, 2) >= 0"
        }
        DbBackend::Postgres => {
            "UPDATE ledger_accounts SET current_balance = current_balance + $1 WHERE account_id = $2"
        }
        DbBackend::Sqlite => {
            "UPDATE ledger_accounts SET current_balance = current_balance + ? WHERE account_id = ?"
        }
        _ => return Err(StatusCode::INTERNAL_SERVER_ERROR),
    };
    let result = txn
        .execute(Statement::from_sql_and_values(
            backend,
            sql,
            vec![signed_delta.into(), account_id.into()],
        ))
        .await
        .map_err(internal_error("update ledger account balance"))?;
    if result.rows_affected() == 0 {
        return Err(StatusCode::BAD_REQUEST);
    }

    Ok(())
}

pub fn internal_error<E: std::fmt::Display>(action: &'static str) -> impl FnOnce(E) -> StatusCode {
    move |err| {
        eprintln!("Failed to {}: {}", action, err);
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

pub async fn delete_purchase(
    State(db): State<DatabaseConnection>,
    Path(purchase_id): Path<i32>,
) -> Result<reqwest::StatusCode, reqwest::StatusCode> {
    let txn = db
        .begin()
        .await
        .map_err(internal_error("begin transaction"))?;

    // Fetch purchase
    let purchase = purchases::Entity::find_by_id(purchase_id)
        .one(&txn)
        .await
        .map_err(internal_error("fetch purchase"))?
        .ok_or(reqwest::StatusCode::NOT_FOUND)?;

    let item_code = purchase.item_code.clone();
    let qty = purchase.quantity;

    // 1. Reverse ledger entries effects on account balances
    let entries = ledger_entries::Entity::find()
        .filter(ledger_entries::Column::ReferenceTable.eq(Some("purchases".to_string())))
        .filter(ledger_entries::Column::ReferenceId.eq(Some(purchase_id)))
        .all(&txn)
        .await
        .map_err(internal_error("fetch ledger entries"))?;

    for entry in entries.iter() {
        if let Some(debit) = entry.debit {
            update_account_balance(&txn, entry.account_id, Some(debit), false).await?;
        }
        if let Some(credit) = entry.credit {
            update_account_balance(&txn, entry.account_id, Some(credit), true).await?;
        }
    }

    // Delete the ledger entries
    ledger_entries::Entity::delete_many()
        .filter(ledger_entries::Column::ReferenceTable.eq(Some("purchases".to_string())))
        .filter(ledger_entries::Column::ReferenceId.eq(Some(purchase_id)))
        .exec(&txn)
        .await
        .map_err(internal_error("delete ledger entries"))?;

    // 2. Update inventory
    if let Some(inv) = inventory::Entity::find_by_id(item_code.clone())
        .one(&txn)
        .await
        .map_err(internal_error("fetch inventory"))?
    {
        let mut active_inv: inventory::ActiveModel = inv.into();
        let current_qty = active_inv.current_qty.take().unwrap_or_default();
        let new_qty = current_qty - qty;

        if new_qty < Decimal::ZERO {
            return Err(reqwest::StatusCode::BAD_REQUEST);
        }

        active_inv.current_qty = Set(new_qty);
        active_inv.last_updated = Set(Utc::now().into());
        active_inv
            .update(&txn)
            .await
            .map_err(internal_error("update inventory"))?;
    } else {
        return Err(reqwest::StatusCode::BAD_REQUEST);
    }

    // 3. delete movement
    inventory_movements::Entity::delete_many()
        .filter(inventory_movements::Column::ReferenceId.eq(Some(purchase_id)))
        .exec(&txn)
        .await
        .map_err(internal_error("delete inventory movements"))?;

    stock_receipts::Entity::delete_many()
        .filter(stock_receipts::Column::PurchaseId.eq(Some(purchase_id)))
        .exec(&txn)
        .await
        .map_err(internal_error("delete stock receipts"))?;

    // 4. Delete the purchase
    purchases::Entity::delete_by_id(purchase_id)
        .exec(&txn)
        .await
        .map_err(internal_error("delete purchase"))?;

    txn.commit()
        .await
        .map_err(internal_error("commit transaction"))?;

    Ok(reqwest::StatusCode::NO_CONTENT)
}
