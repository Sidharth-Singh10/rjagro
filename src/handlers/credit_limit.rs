use crate::models::CreditSummary;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use entity::app_traders;
use sea_orm::{
    prelude::Decimal, ConnectionTrait, DatabaseConnection, DatabaseTransaction, DbBackend,
    EntityTrait, Statement,
};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Approval<T> {
    pub sale: T,
    pub reason: String,
    pub expected_limit: Decimal,
    pub expected_balance: Decimal,
}

pub struct Exception {
    reason: String,
    limit: Decimal,
    balance: Decimal,
}

impl<T> Approval<T> {
    pub fn split(self) -> Result<(T, Exception), StatusCode> {
        let reason = self.reason.trim();
        if !(1..=500).contains(&reason.chars().count()) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok((
            self.sale,
            Exception {
                reason: reason.to_owned(),
                limit: self.expected_limit,
                balance: self.expected_balance,
            },
        ))
    }
}

pub async fn preview(
    State(db): State<DatabaseConnection>,
    Path(id): Path<i32>,
) -> Result<Json<CreditSummary>, StatusCode> {
    let trader = app_traders::Entity::find_by_id(id)
        .one(&db)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    super::trader_app::credit_summary(&db, &trader)
        .await
        .map(Json)
}

// All app balance mutations acquire this lock before reading full history.
// A separate statement after the wait sees the previous commit at READ COMMITTED.
pub async fn locked_balance(
    txn: &DatabaseTransaction,
    id: i32,
) -> Result<(app_traders::Model, Decimal), StatusCode> {
    let trader = if txn.get_database_backend() == DbBackend::Postgres {
        app_traders::Entity::find()
            .from_raw_sql(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT * FROM app_traders WHERE id=$1 FOR NO KEY UPDATE",
                [id.into()],
            ))
            .one(txn)
            .await
    } else {
        app_traders::Entity::find_by_id(id).one(txn).await
    }
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .ok_or(StatusCode::NOT_FOUND)?;
    let balance = super::trader_app::credit_summary(txn, &trader)
        .await?
        .total_dues;
    Ok((trader, balance))
}

pub async fn check(
    txn: &DatabaseTransaction,
    id: i32,
    amount: Decimal,
    approval: Option<&Exception>,
) -> Result<(app_traders::Model, Decimal), StatusCode> {
    let (trader, balance) = locked_balance(txn, id).await?;
    let applied = (-balance).max(Decimal::ZERO).min(amount);
    if let Some(limit) = trader.credit_limit {
        if balance.checked_add(amount).ok_or(StatusCode::BAD_REQUEST)? > limit {
            let approved = approval.ok_or(StatusCode::PAYMENT_REQUIRED)?;
            if approved.limit != limit || approved.balance != balance {
                return Err(StatusCode::CONFLICT);
            }
            return Ok((trader, applied));
        }
    }
    // Never silently convert a stale exception into an ordinary sale.
    if approval.is_some() {
        return Err(StatusCode::CONFLICT);
    }
    Ok((trader, applied))
}

impl Exception {
    pub async fn record(
        self,
        txn: &DatabaseTransaction,
        sale: &entity::batch_sales::Model,
        actor: i32,
    ) -> Result<(), StatusCode> {
        let id = sale.app_trader_id.ok_or(StatusCode::BAD_REQUEST)?;
        // Also reject an admin token whose owner has since lost that role.
        let result = txn.execute(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO credit_limit_overrides(sale_id,trader_id,approved_by,reason,credit_limit,outstanding_before,sale_amount)
             SELECT $1,$2,user_id,$4,$5,$6,$7 FROM users WHERE user_id=$3 AND role='admin'",
            [
                sale.id.into(), id.into(), actor.into(), self.reason.into(),
                self.limit.into(), self.balance.into(), sale.value.into()
            ],
        )).await.map_err(|_|StatusCode::INTERNAL_SERVER_ERROR)?;
        if result.rows_affected() != 1 {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }
}
