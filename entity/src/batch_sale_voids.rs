//! SeaORM Entity for the `batch_sale_voids` table.
//!
//! One row per voided batch sale. The original sale, its journal entries,
//! trader ledger entries and payments are preserved; a void appends its
//! reversal journal and links them to this record.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize, Deserialize)]
#[sea_orm(table_name = "batch_sale_voids")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub void_id: i32,
    #[sea_orm(unique)]
    pub sale_id: i32,
    #[sea_orm(column_type = "Text")]
    pub reason: String,
    pub voided_by: i32,
    pub voided_at: DateTimeWithTimeZone,
    pub txn_group_id: Uuid,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::batch_sales::Entity",
        from = "Column::SaleId",
        to = "super::batch_sales::Column::Id",
        on_update = "NoAction",
        on_delete = "Restrict"
    )]
    BatchSales,

    #[sea_orm(
        belongs_to = "super::users::Entity",
        from = "Column::VoidedBy",
        to = "super::users::Column::UserId",
        on_update = "NoAction",
        on_delete = "Restrict"
    )]
    Users,
}

impl Related<super::batch_sales::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::BatchSales.def()
    }
}

impl Related<super::users::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Users.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
