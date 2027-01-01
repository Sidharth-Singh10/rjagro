use axum::middleware::from_fn_with_state;
use axum::{routing::post, Router};
use entity::sea_orm_active_enums::UserRole;
use sea_orm::DatabaseConnection;

use crate::handlers::batch_requirements::create_stock_return;
use crate::handlers::batch_sales::create_batch_sale;
use crate::handlers::batches::{
    activate_batch_handler, close_batch_handler, create_batch, create_farm_batch_handler,
    stop_bookings_handler,
};
use crate::handlers::farms::create_farm_handler;
use crate::handlers::inserts::{
    create_batch_closure_summary, create_farmer_commission, create_ledger_entry,
};
use crate::handlers::loans::{create_loan, create_loan_payment};
use crate::handlers::metrics::refresh_metrics_handler;
use crate::handlers::other_expenses::create_other_expense;
use crate::handlers::suppliers::create_supplier_payment;
use crate::handlers::timeslots::create_timeslot_handler;
use crate::handlers::traders::create_trader_payment;
use crate::{
    auth::middleware::{require_roles_middleware, RequireRoles},
    handlers::{
        inserts::{
            create_batch_allocation, create_batch_requirement, create_bird_sell_history,
            create_farmer, create_item, create_ledger_account, create_production_line,
            create_supplier, create_trader,
        },
        bird_count_history::create_bird_count_history,
        purchases::create_purchase,
        purchase_orders::create_purchase_order,
    },
};

pub fn insert_routes() -> Router<DatabaseConnection> {
    Router::new()
        .route("/ledger_account", post(create_ledger_account))
        .route("/batch_closure_summary", post(create_batch_closure_summary))
        .route("/batch_sales", post(create_batch_sale))
        .route("/stock_returns", post(create_stock_return))
        .route("/ledger_entry", post(create_ledger_entry))
        .route("/metrics/refresh", post(refresh_metrics_handler))
        .layer(from_fn_with_state(
            RequireRoles::new(&[UserRole::Admin]),
            require_roles_middleware,
        ))
        .route("/production_lines", post(create_production_line))
        .route("/purchases", post(create_purchase))
        .route("/purchase_orders", post(create_purchase_order))
        .route("/items", post(create_item))
        .route("/farmers", post(create_farmer))
        .route("/traders", post(create_trader))
        .route("/suppliers", post(create_supplier))
        .route("/farmer_commission", post(create_farmer_commission))
        .route("/supplier_payment", post(create_supplier_payment))
        .route("/trader_payment", post(create_trader_payment))
        .route("/loan", post(create_loan))
        .route("/loan_payment", post(create_loan_payment))
        .route("/other_expenses", post(create_other_expense))
        .merge(bird_batch_routes())
        .merge(farm_live_routes())
}

/// Bird-count / batch-stock mutation endpoints: Admin + Supervisor only.
/// Kept in its own role-wrapped router so Trader roles cannot reach them even
/// though the legacy route groups above are not all role-scoped yet.
fn bird_batch_routes() -> Router<DatabaseConnection> {
    Router::new()
        .route("/batches", post(create_batch))
        .route("/batch_requirements", post(create_batch_requirement))
        .route("/batch_allocations", post(create_batch_allocation))
        .route("/bird_count_history", post(create_bird_count_history))
        .route("/bird_sell_history", post(create_bird_sell_history))
        .layer(from_fn_with_state(
            RequireRoles::new(&[UserRole::Admin, UserRole::Supervisor]),
            require_roles_middleware,
        ))
}

/// Farm & live-selling batch write endpoints (Admin + Supervisor).
fn farm_live_routes() -> Router<DatabaseConnection> {
    Router::new()
        .route("/farms", post(create_farm_handler))
        .route("/batches/{farm_id}", post(create_farm_batch_handler))
        .route("/batches/{id}/activate", post(activate_batch_handler))
        .route("/batches/{id}/close", post(close_batch_handler))
        .route("/batches/{id}/stop-bookings", post(stop_bookings_handler))
        .route("/batches/{id}/timeslots", post(create_timeslot_handler))
        .layer(from_fn_with_state(
            RequireRoles::new(&[UserRole::Admin, UserRole::Supervisor]),
            require_roles_middleware,
        ))
}
