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
  journal pair **Dr 101 pooled cash / Cr 110 receivable**, and updates both
  account balances. Cash and bank both use the existing pooled account 101
  convention; the channel stays recorded on both receipt rows.
- Partial and full collections are separate receipt transactions. Amounts are
  normalised to 2 decimal places once and reused on the receipt, journal and
  balances. Account balance updates lock the account row to avoid lost updates.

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
