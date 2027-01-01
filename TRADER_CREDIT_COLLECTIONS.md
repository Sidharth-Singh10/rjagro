# Trader credit sales and collections

## Implemented in this change

- Every supervisor order close records a `RECEIVABLE` `batch_sales` row (with
  `app_trader_id` set) and reuses `insert_batch_sales_ledger_entries`, posting
  **Dr 110 Receivable / Cr 108 Revenue** and updating both account balances. The
  trader's app due is derived once from the confirmed order; close does not add
  a manual `trader_ledger_entries` debit.
- `POST /ledger/traders/{id}/payments` is a separate staff-only transaction.
  It keeps the pre-database role denial, derives the actor from the signed-in
  staff subject (`users.user_id`), resolves the linked legacy trader, and
  atomically inserts the app payment row, the linked `trader_payments` receipt
  (`reference_number = app-ledger-<id>`, `created_by = actor`), one balanced
  journal **Dr 101 pooled cash / Cr 110 receivable up to the outstanding
  amount / Cr 113 Customer Advances for the excess**, and updates the affected
  account balances. Cash and bank both use the existing pooled account 101
  convention; the channel stays recorded on both receipt rows.
- Partial and full collections are separate receipt transactions. Amounts are
  normalised to 2 decimal places once and reused on the receipt, journal and
  balances. Order-close measurements (`actual_weight`, `entry_rate`, and the
  weight-entry `actual_weight`) must have at most 2 meaningful decimals so the
  values persisted to `orders` match the values used for `batch_sales` and the
  journal; inputs with extra meaningful decimals are rejected.
- Balance updates use a single atomic signed SQL increment per account, applied
  in ascending account-id order across each sale/receipt. This avoids both lost
  updates and the PostgreSQL deadlock caused by upgrading a foreign-key
  `KEY SHARE` lock to `FOR UPDATE`; the update takes `FOR NO KEY UPDATE`, which
  is compatible with `KEY SHARE`, and SQLite tests use the same increment SQL.

## Advances and cutover (Issue 12)

All app receipts, direct app receivable sales, supervisor closes and linked
debt voids lock the app trader before reading the complete signed balance.
Positive balances are outstanding; negative balances are advances. Available
capacity is `credit_limit - signed_balance` (an unset limit stays unlimited).
Each payment stays a single full receipt even if its journal has three legs.
Replaying the same successful payment key returns the original receipt.

An app receivable sale posts the gross sale pair and, up to the advance
consumed, **Dr 113 / Cr 110** (`batch_sale_advances`, sale ID). A void posts
the exact inverse gross pair and **Dr 110 / Cr 113** for the portion exceeding
current outstanding (`batch_void_advances`, void ID). These transfers share
the event's journal group and actor. They never create another app debit or
payment. A ₹12,000 receipt against ₹10,000 outstanding leaves ₹2,000 in 113;
a ₹5,000 sale consumes it and leaves ₹3,000 outstanding. Cash sales and
unlinked legacy transactions do not use the app advance.

### Release checklist

1. Back up the books. Pause all writers, including legacy collections, sales,
   closes and voids; drain in-flight transactions. Apply the existing app,
   audited void, payment idempotency and credit migrations first. Run
   `psql -X -v ON_ERROR_STOP=1 -f trader_advances.sql` on the intended database.
   The migration reserves account 113, fails on an incompatible account or
   duplicate name, and preserves existing balances. Investigate conflicts
   before proceeding. It does not allocate old credits.
2. Save the following report at the cutover timestamp. Confirm every app
   balance with its orders, reversals, linked receipts and opening records.
   Keep unallocated legacy activity separate, including legacy accounts shared
   by multiple app traders. Stop on unexplained differences.

```sql
WITH balances AS (
  SELECT a.id, a.linked_trader_id,
         COALESCE((SELECT sum(total_amount) FROM orders
                   WHERE trader_id = a.id AND status = 'CONFIRMED'), 0)
       + COALESCE((SELECT sum(CASE WHEN type = 'debit' THEN amount ELSE -amount END)
                   FROM trader_ledger_entries WHERE trader_id = a.id
                   AND type::text IN ('debit','payment','reversal')), 0) AS net
  FROM app_traders a
)
SELECT *, greatest(net,0) AS outstanding, greatest(-net,0) AS advance,
       sum(greatest(-net,0)) OVER () AS expected_113
FROM balances ORDER BY id;

SELECT account_id, name, current_balance FROM ledger_accounts
WHERE account_id IN (101,108,110,113);
```

3. For each verified pre-cutover app credit still carried as a credit in 110,
   have accounting approve a **one-time Dr 110 / Cr 113** for that amount.
   Check prior cutover references and amounts first. Append balanced
   `ledger_entries` with one new group UUID per trader, `reference_table =
   'app_advance_cutover'`, `reference_id = app trader ID`, date, staff actor
   and approval reference. In the same transaction increment both stored
   balances by that amount (110 then 113). Never duplicate an adjustment,
   edit prior entries, create cash/revenue, or add an app receipt. If the
   historical offset was elsewhere, require a separately approved accounting
   reconciliation before enabling writes.
4. Re-run the report. Account 113 must equal total advances; reconcile 110
   against total outstanding plus independently verified legacy receivables.
   Check journal groups balance and cash/revenue are unchanged. Switch all
   writers together, refresh financial metrics, then resume. Repeat this
   reconciliation after the first receipts, sales and voids. If rollback is
   needed, pause writes and reconcile all new groups before reverting; older
   writers cannot consume 113. Keep the account and journal history.

## Reverse direction: legacy web receipts (scope and limitation)

The legacy route `POST /insert/trader_payment` still records a
`trader_payments` receipt for a legacy `traders.trader_id`. It does **not**
automatically mirror the payment into `trader_ledger_entries` (the app ledger).

Why not mirror automatically:

- A linked app trader can have legacy debt that predates app credit sales. The
  legacy receipt payload carries only a legacy trader ID, amount, date, mode and
  free-text reference; it has no order ID, app trader ID or allocation key.
- Mirroring every legacy receipt for a linked trader would subtract it from the
  app balance even when it settled pre-cutover legacy debt, mixing two sets of
  books and overstating app collections.
- Conversely, filtering only "new" legacy receipts is not possible without a
  reliable link, because sale dates and receipt dates do not establish which
  debt was settled.

Safe handling:

1. Until an explicit link exists, collect app credit sales only through the app
   ledger payment action. That action writes both the app receipt and the legacy
   `trader_payments` receipt, so web and app views stay aligned for collections
   made through the app.
2. Treat legacy receipts on linked traders as legacy-book settlements unless an
   explicit allocation proves otherwise. Reconcile opening/app-cutover balances
   for each linked trader before collecting disputed amounts.
3. A follow-up migration should add an explicit receipt/allocation link (for
   example an optional `app_trader_id`/`app_order_id` or shared receipt key on
   `trader_payments`), let the legacy web form choose the target app sale, and
   only then mirror or post once into the app ledger. Do not backfill or change
   historical receipts as part of this change.

## Unreconciled legacy order collection risk

New supervisor order credit sales are written to `batch_sales` with the linked
legacy `trader_id`, so the legacy web `amount_due` includes those new app order
sales. A collector using the legacy web route `POST /insert/trader_payment` for
that legacy trader can therefore record a receipt that settles the legacy view
but does not reduce the app trader's `trader_ledger_entries` balance. The app
will keep showing the order as due, and a second collection through the app
route would post another receipt/journal (over-collection risk).

Operational control until an explicit allocation exists: do not collect linked
app order credit sales through the legacy web payment form; use the app ledger
payment action, which writes both books. Reconcile each linked trader's legacy
receipts and app receipts against separately agreed opening/cutover balances
before treating either balance as collectible. Existing/historical legacy
receipts and balances are intentionally left unchanged by this code change.
