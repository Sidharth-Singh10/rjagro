---
table: batch_bird_movements
schema_hash: pending-sync
last_schema_verified: pending
semantic_confidence: documented
---

# batch_bird_movements

## Purpose

Append-only signed whole-bird movement ledger for each batch. Authoritative
writer path is `src/handlers/bird_ledger.rs`; `batches.current_bird_count` is
updated atomically in the same transaction. Rows are never updated or deleted
(trigger-enforced); reversals append an opposite row with
`reverses_movement_id` and a unique `(source_table, source_id, movement_type)`.

## Key columns

- `batch_id` — batch whose live stock changed.
- `movement_type` — `initial`, `opening`, `chick_allocation`, `addition`,
  `mortality`, `sale`, `sale_reversal`, `stock_return`,
  `stock_return_reversal`, `addition_reversal`, `mortality_reversal`.
- `qty_change` — signed whole birds, never zero.
- `balance_after` — `batches.current_bird_count` after this movement.
- `actor_id`, `source_table`, `source_id` — who caused it and which row.
- `reverses_movement_id` — original movement for reversal rows.

## Generated schema

Apply `batch_bird_ledger_schema_additions.sql` then run `./db-knowledge sync`
against the live database to generate the structural block. See
`BATCH_BIRD_LEDGER.md` for the reconciliation report and operator process.
