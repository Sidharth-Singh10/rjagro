# 2027-01-01 — Append-only batch bird movement ledger

## Why

`batches.current_bird_count` had several independent writers: batch creation,
chick requirement approval, manual bird-count history, reads, and no sale/return
writer at all. Sales checked only an optional `batch_closure_summary` row, so
direct sales could oversell without a summary or race supervisor closes; chick
stock returns left the batch count inflated (ST-05); deleting sales did not
restore birds; closure summaries trusted stale payload stock. Existing batches
also had no trustworthy audit trail to reconstruct opening stock.

## What changed

- New append-only table `batch_bird_movements` (signed whole `qty_change`,
  `balance_after`, actor, typed source link, unique source key, update/delete
  trigger) and reconciliation fields on `batches`
  (`bird_ledger_opening_count`, `bird_ledger_reconciled_at`,
  `bird_ledger_reconciled_by`).
- One shared mutation path `src/handlers/bird_ledger.rs`: whole positive
  quantity validation, batch row lock on PostgreSQL, reconciliation gate,
  atomic conditional balance update (no negative/overflow, works without a
  summary), unique movement append.
- Wired writers: initial batch placement, chick allocation (auto history log is
  not double-counted), manual additions/mortality + deletion reversal, direct
  web sales + supervisor close + sale reversal, chick stock returns + deletion
  reversal. `bird_sell_history` explicitly remains a non-stock log.
- Closure summary `available_chicken_count`/`initial_chicken_count` derive from
  live batch stock and ignore stale payloads; sales/returns refresh summary
  stock. Metrics/PDF/frontend use recorded `bird_count_history.deaths` rather
  than stock arithmetic, so sold/returned birds are never counted as deaths.
- Review hardening: checked numeric whole-count conversion (accepts `10.00`),
  per-line and FIFO whole validation, locked requirement claim/decline guard,
  requirement-derived return batch ownership even when `line.batch_id` is NULL,
  deterministic shared inventory/lot locks, re-read return under lock on
  deletion, feed/medicine not blocked by bird reconciliation, separate
  addition/mortality movements with both reversals, summary sync on all
  movements, JWT-derived actors, Trader-role denial on bird mutation routes, DB
  non-negative reconciled-stock constraint, and regression tests including
  frontend `tsc --noEmit`.
- Additive SQL `batch_bird_ledger_schema_additions.sql` plus evidence-only view
  `batch_bird_reconciliation_report` and explicit
  `reconcile_batch_bird_opening(...)` function. No existing batch is
  auto-backfilled. Full operator rollout process is in `BATCH_BIRD_LEDGER.md`.

## Verification

Offline `cargo test` covers whole-quantity rejection, oversell without summary,
direct sale vs supervisor close shared guard, transactional rollback after a
later financial write fails, sale/return/history reversals exactly once,
legacy source no-double-adjustment, initial placement vs later chick allocation,
stale summary payload, unreconciled batch blocking, and file-SQLite concurrent
sales. On isolated PostgreSQL, the migration ran twice. A direct sale and a
supervisor close each attempted to sell 60 of 100 birds without a summary.
Exactly one sale committed, leaving 40 birds. Separate checks verified opening
reconciliation, rejection of repeat reconciliation and negative counts, and
the append-only trigger. Production rollout still requires a maintenance window.
