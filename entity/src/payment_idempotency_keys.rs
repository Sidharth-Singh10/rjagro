//! Durable idempotency records for trader payment writes.
//!
//! A row is claimed inside the same database transaction as the payment and
//! its ledger effects. The committed response is replayed for retries with the
//! same authenticated actor, endpoint and client-generated key by loading the
//! immutable payment/ledger row referenced by `result_id`. Raw request payloads
//! and response copies are not stored — only a SHA-256 fingerprint of the
//! semantic request fields and the result id.

use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "payment_idempotency_keys")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub actor_id: i32,
    pub endpoint: String,
    pub idempotency_key: Uuid,
    pub trader_id: i32,
    pub request_hash: String,
    pub response_status: i32,
    pub result_id: Option<i32>,
    pub created_at: DateTimeWithTimeZone,
    pub completed_at: Option<DateTimeWithTimeZone>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
