//! Append-only signed whole-bird movement ledger for a batch.
//!
//! `batches.current_bird_count` is the authoritative running balance. Each row
//! here is one signed change with an actor and a typed source link. Rows are
//! never updated or deleted; reversals are new rows.

use sea_orm::entity::prelude::*;
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq, Serialize)]
#[sea_orm(table_name = "batch_bird_movements")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub movement_id: i32,
    pub batch_id: i32,
    #[sea_orm(column_type = "Text")]
    pub movement_type: String,
    pub qty_change: i32,
    pub balance_after: i32,
    pub movement_date: Date,
    pub actor_id: Option<i32>,
    #[sea_orm(column_type = "Text")]
    pub source_table: String,
    pub source_id: i32,
    pub reverses_movement_id: Option<i32>,
    #[sea_orm(column_type = "Text")]
    pub notes: String,
    pub created_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
    #[sea_orm(
        belongs_to = "super::batches::Entity",
        from = "Column::BatchId",
        to = "super::batches::Column::BatchId",
        on_update = "NoAction",
        on_delete = "Restrict"
    )]
    Batches,
}

impl Related<super::batches::Entity> for Entity {
    fn to() -> RelationDef {
        Relation::Batches.def()
    }
}

impl ActiveModelBehavior for ActiveModel {}
