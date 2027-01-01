use axum::{
    middleware,
    routing::{post, put},
    Router,
};
use entity::sea_orm_active_enums::UserRole;
use sea_orm::DatabaseConnection;

use crate::{
    auth::middleware::{require_roles_middleware, RequireRoles},
    handlers::batch_requirements::{
        approve_batch_requirement_by_id_handler, approve_batch_requirement_handler,
        decline_batch_requirement_handler,
    },
    handlers::batch_sales::void_batch_sale,
};

pub fn admin() -> Router<DatabaseConnection> {
    Router::new()
        .route(
            "/decline_batch_requirement/{requirement_id}",
            put(decline_batch_requirement_handler),
        )
        .route(
            "/approve_batch_requirement",
            post(approve_batch_requirement_handler),
        )
        .route("/batch_sales/{id}/void", post(void_batch_sale))
        .route(
            "/batch_sales/approve-credit",
            post(crate::handlers::batch_sales::approve_direct_sale),
        )
        .route(
            "/orders/{id}/approve-credit",
            post(crate::handlers::supervisor_app::approve_close),
        )
        .route(
            "/approve_batch_requirement/{requirement_id}",
            post(approve_batch_requirement_by_id_handler),
        )
        .layer(middleware::from_fn_with_state(
            RequireRoles::new(&[UserRole::Admin]),
            require_roles_middleware,
        ))
}
