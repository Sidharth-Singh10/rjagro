# Batch bird movement ledger (Issue 08 Option C)

`batches.current_bird_count` is the authoritative live bird stock for a batch.
Every physical bird change now goes through one shared path
(`src/handlers/bird_ledger.rs`):

1. validate a positive, whole, non-overflowing bird quantity;
2. lock the batch row (PostgreSQL `FOR UPDATE`) in the caller transaction and
   require an explicit opening reconciliation;
3. atomically conditional-update `current_bird_count` (and `initial_bird_count`
   for chick placements/returns) so the balance can never go negative or
   overflow – even without a `batch_closure_summary` row;
4. append one signed row to `batch_bird_movements` with actor, typed source
   link (`source_table`, `source_id`) and a unique
   `(source_table, source_id, movement_type)` key.

There is **no reservation at booking**. Stock is only deducted when a sale is
actually confirmed (direct web sale or supervisor order close), using the same
guard.

## Movement types and sources

| Movement | Writer | Source | Effect on current / initial |
|---|---|---|---|
| `initial` | `create_batch` | `batches` | `+N` / already set to `N` |
| `chick_allocation` | `approve_and_allocate` (Chicks only) | `batch_allocations` | `+N` / `+N` |
| `addition` / `mortality` | `create_bird_count_history` | `bird_count_history` | separate signed movements / `0` |
| `sale` | `create_batch_sale`, supervisor `close_order_in_txn` | `batch_sales` | `-N` / `0` |
| `sale_reversal` | `void_batch_sale` | `batch_sales` | `+N` / `0` |
| `stock_return` | `process_stock_return` (Chicks only) | `stock_returns` | `-N` / `-N` |
| `stock_return_reversal` | `process_delete_stock_return` | `stock_returns` | `+N` / `+N` |
| `addition_reversal` / `mortality_reversal` | `delete_bird_count_history` | `bird_count_history` | opposite of each movement / `0` |
| `opening` | operator reconciliation SQL only | `batches` | sets verified opening |

`bird_count_history` remains an informational log. Additions and deaths on the
same record are preserved as two separate movements (including equal values that
net to zero) and both are reversed once when the record is deleted. The
chick-allocation auto row does **not** carry its own ledger movement (the
movement belongs to the allocation), so deleting that log row cannot
double-adjust stock. Stock returns do not create `deaths` rows: returned birds
are not mortality.
`bird_sell_history` is a legacy log and is deliberately **not** a physical stock
writer (otherwise a sale mirrored into `batch_sales` would be deducted twice).

Reversals append a new opposite movement once and link
`reverses_movement_id`. Deleting a legacy source that predates the ledger has no
movement row and is a deliberate no-op on stock: its effect is already inside the
verified opening count, so it is never applied twice. Sale reversal restores
applicable birds exactly once through `reverse_if_ledgered` in the audited void transaction.

## Lock ordering and rollback

For batch stock mutations the order is:

1. owning batch row for changes to live birds; feed and medicine do not require
   a verified opening count,
2. order row for supervisor close, or sale and linked order for an audited void,
3. requirement row (re-read and conditionally claimed while still `pending`;
   declines take the same row lock / conditional transition),
4. child rows: stock-return row (re-read under lock on delete), allocation line,
   shared inventory row, then stock-receipt lots in ascending `lot_id` order
   (FIFO processed after locking all candidate lots),
5. shared financial accounts in ascending account ID order, with atomic increments.

Locks on shared inventory and lot rows serialise chick allocations/returns
across different batches. Direct sale, supervisor close, stock return,
allocation and closure summary all update `batch_bird_movements`,
`batches.current_bird_count`, ledger entries and summary rows inside one database
transaction. Any failure rolls all of them back, including the sale/order/
financial writes. Existing closure summaries are synced on every movement
(initial, allocation, manual history, sales, returns and all reversals).

`batch_closure_summary.available_chicken_count` and `initial_chicken_count` are
derived from the live batch row on close, sale, sale reversal, stock return and
return reversal. The client payload is never trusted for stock.

## Migration and cutover (operator process)

Schema file: `batch_bird_ledger_schema_additions.sql` (additive, idempotent).

**This repository change was prepared offline and no migration or report was run
against a live database.** Run the steps below in a maintenance window with
application writes stopped:

1. **Back up** the database and capture the existing state.
2. **Apply** `batch_bird_ledger_schema_additions.sql` after the order and sale
   void migrations. Its report excludes voided sales.
   Existing `batches` rows intentionally receive `bird_ledger_reconciled_at =
   NULL`; nothing is backfilled or guessed.
3. **Review the report** (evidence only, not a proposed count):

   ```sql
   SELECT *
   FROM batch_bird_reconciliation_report
   WHERE bird_ledger_reconciled_at IS NULL
   ORDER BY batch_id;
   ```

   The report shows current stored count, initial count, recorded sales
   (`batch_sales`), legacy `bird_sell_history`, manual history additions/deaths,
   chick allocation/return totals and any closure summary counts. Reconcile
   against physical/operational records. Do **not** blindly copy
   `current_bird_count` or any computed column.
4. **For each batch, confirm one opening count explicitly** and call:

   ```sql
   BEGIN;
   SELECT reconcile_batch_bird_opening(
       <batch_id>,
       <verified_live_birds_now>,   -- whole number, non-negative, verified by operator
       <operator_user_id>,
       '<verification basis / investigation note>'
   );
   COMMIT;
   ```

   The function locks the batch, refuses already-reconciled batches or batches
   with existing movements, sets `current_bird_count` to the verified count,
   stores the reconciliation actor/time/opening count, syncs any existing
   closure summary counts, and appends one `opening` movement when the count is
   non-zero. Batches with verified `0` are reconciled with no movement row. The
   migration also adds a database CHECK constraint enforcing non-negative
   reconciled `current_bird_count`/`initial_bird_count`.
5. **Deploy the new application code** before reopening traffic. Any batch left
   unreconciled is blocked from bird/batch-stock mutations with a conflict error
   until reconciled. New batches created by the new code self-record their
   opening reconciliation in the same transaction (farm/live batch starts at 0
   with opening 0).
6. Re-run:

   ```sql
   SELECT batch_id, current_bird_count, bird_ledger_opening_count,
          ledger_net_qty, current_minus_ledger
   FROM batch_bird_reconciliation_report;
   ```

   After cutover, reconciled rows should show `bird_ledger_opening_count IS NOT
   NULL` and `current_minus_ledger = 0` (for a reconciled batch with no new
   movements after cutover, ledger net equals the opening/initial movement).

There is no bulk backfill script and the migration does not mark existing
batches reconciled. Rollback before traffic resumes is dropping the new
columns/table/function/view and reverting the code; after cutover, movements are
append-only evidence and should not be deleted.

## Reporting and frontend assumptions

- `available_chicken_count` / `current_bird_count` = live birds on hand (already
  net of sales and chick returns), **not** birds sold.
- Total birds sold is the sum of active `batch_sales.quantity` (never the available
  stock fallback).
- Mortality uses explicitly recorded `bird_count_history.deaths` everywhere
  (metrics, PDF and frontend), never `initial - current - sold`: manual
  additions, stock returns and legacy opening reconciliation distort stock
  arithmetic. Sold and returned birds are never counted as deaths.
- Bird mutation routes under `/insert` and `/delete` are role-guarded against
  Trader roles (bird batch/stock writes allow Admin/Supervisor, financial bird
  sale/return/delete routes remain Admin); actors are taken from the JWT
  subject, never from client payload `created_by`/`allocated_by` fields.
- Feed/medicine allocation and stock returns are not blocked by a missing bird
  opening reconciliation.
- Recommended verification SQL (run after reconciliation, should return no rows
  for reconciled batches except intentional legacy opening differences):

```sql
SELECT b.batch_id, b.current_bird_count, m.ledger_net
FROM batches b
LEFT JOIN (
    SELECT batch_id, SUM(qty_change) AS ledger_net
    FROM batch_bird_movements GROUP BY batch_id
) m ON m.batch_id = b.batch_id
WHERE b.bird_ledger_reconciled_at IS NOT NULL
  AND b.current_bird_count <> COALESCE(m.ledger_net, 0);
```

## Known scope / limitations

- An audited void restores stock only when the original sale has a recorded
  bird movement. Reconcile physical returns for pre-ledger sales separately.
  The same transaction reverses the linked charge and preserves receipts.
- Reconciliation report evidence columns may include duplicates across sources
  (for example `create_batch` creates both an initial allocation line and a
  batch opening count); the operator reconciles the verified physical count, not
  a formula.
- PostgreSQL row locks/atomic guards are implemented; SQLite tests validate logic
  and a file-based concurrent sale test, but production concurrency should be
  confirmed under PostgreSQL during rollout.
