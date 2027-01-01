---
table: payment_idempotency_keys
schema_hash: pending-live-sync
last_schema_verified: 2027-01-01
semantic_confidence: documented
---

# payment_idempotency_keys

> Structural facts below are from `payment_idempotency_schema_additions.sql`;
> run `./db-knowledge sync` after applying it to refresh the live snapshot.

## Purpose

Durable idempotency claims and original successful JSON responses for the two
trader payment write endpoints. A row is inserted inside the same transaction
as the payment/ledger effects and updated with the response before commit.

## Database

PostgreSQL · schema `public`

## Owner

Backend: `src/handlers/payment_idempotency.rs` (used by
`src/handlers/trader_ledger.rs` and `src/handlers/traders.rs`).

## Consumers

Both payment POST handlers; replay lookup is scoped by authenticated actor,
endpoint and client UUID.

## Columns

| Column | Type | Nullable | Default |
|---|---|---|---|
| id | uuid | no | — |
| actor_id | integer | no | — |
| endpoint | varchar(100) | no | — |
| idempotency_key | uuid | no | — |
| trader_id | integer | no | — |
| request_hash | char(64) | no | — |
| response_status | integer | no | 0 |
| result_id | integer | yes | — |
| created_at | timestamptz | no | CURRENT_TIMESTAMP |
| completed_at | timestamptz | yes | — |

## Constraints / Indexes

- Primary key `id`
- Unique `(actor_id, endpoint, idempotency_key)` — claim scope; trader and
  payload hash are compared after a duplicate-key conflict to return 409.
- Checks: `idempotency_key <> nil uuid`, `char_length(request_hash) = 64`,
  `result_id IS NULL OR result_id > 0`.
- Index `(actor_id, trader_id, created_at)` for lookup/audit.

## Data Flow

Payment request -> authenticate/authorize -> validate UUID key/payload ->
insert claim in transaction -> write payment + ledger effects -> store
endpoint-specific result id -> commit all atomically. Concurrent duplicate waits
on the unique index, then rolls back and replays by loading the committed
result row; changed semantic fields under the same key return 409.

## Important Invariants

- `request_hash` is SHA-256 of canonical semantic payload only; raw notes,
  references and screenshot URLs are not stored in the fingerprint.
- `result_id` references the immutable endpoint-specific payment/ledger row
  (`trader_payments.payment_id` for legacy receipts or
  `trader_ledger_entries.id` for app ledger payments). The original response is
  reconstructed from that row on replay; no response-body copy is stored here,
  avoiding duplicate notes/reference/screenshot payloads.
- Rows are append-only history; do not delete casually.
- No foreign keys on purpose so idempotency history survives actor deletion.
