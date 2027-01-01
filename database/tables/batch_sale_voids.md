---
table: batch_sale_voids
semantic_confidence: documented
---

# batch_sale_voids

## Purpose

Append-only audit and idempotency record for audited voiding of `batch_sales`.
One row per voided sale (`sale_id` unique): mandatory nonblank reason, admin
actor from JWT, timestamp and the new reversal journal `txn_group_id`.

## Database

PostgreSQL · schema `public`

## Owner

`src/handlers/batch_sales.rs` (`void_batch_sale`). Added by
`batch_sale_voids_schema_additions.sql`; enum additions live in
`batch_sale_voids_enum_additions.sql`.

## Consumers

Admin void history endpoint `GET /getall/batch_sale_voids?batch_id=`, active-sale
exclusion filters across reporting queries, and reconciliation queries in
`database/history/2027-01-01-batch-sale-voids.md`.

## Columns

| Column | Type | Notes |
|---|---|---|
| void_id | serial | primary key |
| sale_id | integer | unique FK to `batch_sales(id)`, ON DELETE RESTRICT |
| reason | text | `CHECK (btrim(reason) <> '')` |
| voided_by | integer | FK to `users(user_id)`, ON DELETE RESTRICT |
| voided_at | timestamptz | default `now()` |
| txn_group_id | uuid | unique; new group of inverse `ledger_entries` |

## Invariants

- One void per sale; original sale, journal, payments and audit history remain.
- Inverse journal rows reference `reference_table = 'batch_sale_voids'`,
  `reference_id = void_id`; their group balances (INV-1, INV-8).
- No historical backfill; ambiguous/unsafe legacy rows fail closed with `409`.
