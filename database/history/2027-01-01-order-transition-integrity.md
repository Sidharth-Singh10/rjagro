# 2027-01-01 — order transition integrity and supervisor sale linkage

## Change

- Supervisor order actions (`close`, `enter weight`, `clear weight`, `reject`),
  trader cancellation, and batch closure now run under PostgreSQL row locks in
  a deterministic order: owning `batches` row first, then `orders` row(s), then
  financial rows.
  - Ordinary order actions take the batch `FOR SHARE` (matching booking
    creation) and the order `FOR UPDATE`.
  - Supervisor close takes the batch `FOR UPDATE` because it updates
    batch-level financial totals; batch closure also takes the batch
    `FOR UPDATE`.
  - Batch closure locks its pending orders in ascending `order_id` order and
    expires them through the dedicated `expire_pending_orders_for_batch`
    helper.
- All order status writes use guarded `UPDATE ... WHERE status = <expected>`
  and map lost races / invalid source states to `409 Conflict` (existing
  authorization and `404` ownership behavior preserved). Clearing weight on a
  closed batch is rejected with `409` so it cannot recreate a pending order
  after batch expiry.
- Supervisor close writes `batch_sales.order_id`; direct sales explicitly set
  it to `NULL`. Audit entries and transactional ledger/closure effects remain
  unchanged and only commit for the winning transition. It is integrated with
  the Issue 03 credit policy: supervisor closes record `RECEIVABLE` sales with
  `app_trader_id`, round once, post Dr 110 / Cr 108, and leave the trader due to
  the confirmed order without a manual app-ledger debit.
- Batch closure summary reads now lock the row (`FOR UPDATE`). It builds on
  Issue 03's atomic signed balance increments (`update_account_balance`) and
  `update_account_balances`, which apply updates in ascending account-id order
  (108 then 110 for order-close receivables, 101 then 110 for collections)
  without `SELECT ... FOR UPDATE` on ledger accounts; this avoids FK `KEY SHARE`
  upgrade deadlocks while keeping deterministic posting order.
- Added migration `batch_sales_order_id_additions.sql`:
  - nullable `batch_sales.order_id integer`,
  - FK `fk_batch_sales_order_id` to `orders(order_id)` (`ON DELETE RESTRICT`,
    so a linked sale cannot lose its order linkage),
  - partial unique index `uq_batch_sales_order_id` on non-null `order_id`.
- Updated `entity/src/batch_sales.rs` and `entity/src/orders.rs` for the new
  column/relation.
- Added PostgreSQL concurrency integration tests in
  `src/handlers/order_transition_tests.rs` (skipped unless
  `RJAGRO_TEST_DATABASE_URL` names an isolated test database).

## Reason

Concurrent supervisor/trader actions on the same order could overwrite each
other from stale reads (for example two closes both appending a sale and
posting ledger entries), and batch closure could race pending-order actions or
booking creation. Linking supervisor-closed sales to the source order makes the
financial transaction traceable and prevents duplicates at the database level.

## Impact

- `batch_sales` has a new nullable column/foreign key and partial unique index.
- Existing direct and historical sales remain unlinked (`order_id IS NULL`);
  no historical rewrite or backfill is performed.
- Supervisor/trader app conflict responses are `409` when the order is no
  longer in the required source state; validation payload errors remain `400`.
- Integrates with Issue 03 credit collections (including its precision guards
  and atomic balance increments); `credit_flow_tests` schema and assertions
  include the order link, `409` conflict, precision rejection, and receivable
  behaviors.

## Migration and rollout

Migration file: `batch_sales_order_id_additions.sql`.

1. Apply the SQL to a database backup/fresh schema using the repo convention
   (there is no migration runner; the script is idempotent):
   `psql "$DATABASE_URL" -f batch_sales_order_id_additions.sql`.
2. Verify the nullable column, FK, and partial unique index exist; existing
   rows must all have `order_id IS NULL`.
3. Deploy the API containing this change. Older API instances remain
   compatible with the nullable column during a rolling deploy; avoid mixing
   old/new close writers for the same order if possible.
4. After applying the migration in an environment with live DB access, run
   `./db-knowledge sync` and review `database/tables/batch_sales.md` /
   `orders.md` generated schema blocks (this work did not touch the live
   database and deliberately did not hand-edit generated blocks).

Rollback: revert the API first. The schema change is additive/nullable; if it
must be removed, drop `uq_batch_sales_order_id`, `fk_batch_sales_order_id`, and
the `order_id` column only after no deployed code writes/reads it.

## Verification

Run offline tests:

```bash
cargo test --offline
```

Run PostgreSQL concurrency integration tests only against an explicitly
isolated test database (database name must contain `test`; never point at the
application database):

```bash
RJAGRO_TEST_DATABASE_URL=postgres://postgres@127.0.0.1:55432/rjagro_test \
  cargo test --offline order_transition_tests -- --nocapture --test-threads=1
```

The tests load the schema plus `batch_sales_order_id_additions.sql` into the
disposable test database and force competing requests to wait on the batch lock
before releasing both, covering close/close, close/reject, close/clear,
weigh/cancel, duplicate batch close, close batch/weigh, close batch/clear,
booking/close batch, linked/direct/historic sale uniqueness, and concurrent
receivable close versus Dr 101/Cr 110 collection lock ordering.
