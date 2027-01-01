# 2027-01-01 — Audited batch sale voids (issue 05 Option B)

## Change

Permanent batch-sale deletion is retired. The `DELETE /delete/batch_sales/{id}`
route and frontend delete helper are removed. Sales are now voided through
`POST /admin/batch_sales/{id}/void` by an authenticated admin with a mandatory
non-blank reason. The actor is taken from the JWT `sub`, never from the body.

Migration files:

- `batch_sale_voids_enum_additions.sql` — adds `REVERSED` to `order_status`
  and `reversal` to `ledger_entry_type`. Must run as its own transaction/autocommit
  step, before code that writes those values.
- `batch_sale_voids_schema_additions.sql` — creates `batch_sale_voids` (one row
  per sale, unique `sale_id`, nonblank reason check, actor FK, timestamp,
  reversal transaction group) and adds `trader_ledger_entries.batch_sale_id`
  with a restrictive FK and one-debit/one-reversal uniqueness per sale.
  It verifies that issue 04 has already added `batch_sales.order_id`; it does
  **not** duplicate or alter that column/constraint.

## What a void does (single locked transaction)

1. Locks the `batch_sales` row; a second void returns `409 Conflict`.
2. Reads the issue-04 `batch_sales.order_id` link and locks/validates the
   original `ledger_entries` rows referencing the sale: exactly one transaction
   group, balanced, no negative/zero-sided ambiguity, totals equal `sale.value`.
3. Appends a `batch_sale_voids` row with reason, JWT admin actor, timestamp and
   a new `txn_group_id`.
4. Appends inverse `ledger_entries` using the **actual original account ids and
   amounts** (swapping debit/credit, e.g. works for issue 03's Dr 110 / Cr 108
   receivable sales and old Dr 101 / Cr 108 cash sales). Referenced by
   `reference_table = 'batch_sale_voids'`, `reference_id = void_id`; original
   journal rows are never edited or deleted. Account balances are locked and
   adjusted by the inverse deltas.
5. Reverses the trader charge exactly once:
   - Linked `CONFIRMED` order: status becomes `REVERSED` (new enum value),
     with an `audit_log` row (`action = 'sale_voided'`). No trader-ledger
     reversal is posted because order debits are derived from order status.
   - Direct web app-trader receivable sale: finds the one manual
     `trader_ledger_entries` debit linked by `batch_sale_id`, validates amount
     and trader, and appends a `reversal` row linked to the same sale. The
     original debit is preserved.
   - Direct sales without an app debit: no app-ledger row is added.
6. Locked `batch_closure_summary` (if present) gets `available_chicken_count`
   restored by the sale quantity and `revenue`/`gross_profit` recomputed from
   the active sale totals and expenses. Missing summaries simply have nothing
   to update.
7. Payments are never deleted or edited. After the charge is reversed, prior
   partial/full receipts remain and become available credit (negative balance /
   extra remaining credit).

## Active reporting changes

Voided sales stay in `batch_sales` but are excluded from all active totals by
`NOT EXISTS (SELECT 1 FROM batch_sale_voids v WHERE v.sale_id = ...)` or the
entity filter helper:

- `get_traders_handler` legacy amount due, `get_trader_receivables`, legacy
  trader ledger SQL (`src/handlers/traders.rs`, `src/handlers/fetch_all.rs`)
- `get_batch_sales_handler` (active by default; admin may pass
  `include_voided=true` for reconciliation) and `get_sales_by_batch_id_handler`
- metrics snapshots sales revenue/kg/birds and closed-batch per-kg values
- aggregate FCR weight CTE
- batch closure summary revenue source (`src/handlers/inserts.rs`)
- PDF batch sales info (with zero-denominator guards when all sales are voided)
- frontend closure tables no longer fall back to `available_chicken_count` when
  a batch has no active sales (prevents phantom sold birds)
- app trader credit summary and ledger subtract `reversal` manual rows; order
  debits come from `CONFIRMED` orders only, so `REVERSED` is excluded naturally

Admin web batch details shows active sales with a Void Sale action and
mandatory reason dialog, plus a Void History panel fed by the admin-only
`GET /getall/batch_sale_voids?batch_id=` endpoint. Voided sales remain visible
there with reason, actor and timestamp.

## Deployment order

1. Back up the database.
2. Apply the issue 04 migration (`batch_sales.order_id`, unique FK).
3. Run `batch_sale_voids_enum_additions.sql` on its own (autocommit). Do not
   combine enum `ADD VALUE` with statements that use the new values in the same
   transaction.
4. Apply `batch_sale_voids_schema_additions.sql` (additive; no backfill).
5. Deploy the integrated backend (03 + 04 + 05). Prefer a short write pause
   while applying steps 3–5 so no direct sale is created by the old backend
   between the column deployment and the new backend that sets `batch_sale_id`.
6. Deploy the admin frontend.

Rollback: the schema is additive, but `REVERSED` orders and `reversal` trader
rows may exist after the first void. Do not point an old build at a database
containing those enum values without checking that it can decode them; restore
from backup or retain the new backend for reads. Enum values cannot be dropped
in place safely.

## Reconciliation (no automatic historical backfill)

The void endpoint fails closed (`409 Conflict`) and writes nothing for legacy
or inconsistent cases. Reconcile explicitly before retrying:

### 1. Legacy direct app-trader receivable sale with no linked manual debit

```sql
SELECT s.id AS sale_id, s.batch_id, s.trader_id, s.app_trader_id,
       s.value, s.created_at
FROM batch_sales s
WHERE s.app_trader_id IS NOT NULL
  AND s.payment_type = 'RECEIVABLE'
  AND NOT EXISTS (SELECT 1 FROM batch_sale_voids v WHERE v.sale_id = s.id)
  AND NOT EXISTS (
      SELECT 1 FROM trader_ledger_entries t
      WHERE t.batch_sale_id = s.id AND t.type = 'debit'
  )
ORDER BY s.id;
```

Never auto-match by amount/trader/time. Inspect candidates manually, verify
the intended debit row, and record the reconciliation decision before adding
the explicit link or otherwise correcting the ledger.

### 2. Legacy supervisor order sale without `batch_sales.order_id`

```sql
SELECT s.id AS sale_id, s.batch_id, s.trader_id, s.value, s.created_at,
       o.order_id, o.status, o.total_amount, o.confirmed_at
FROM batch_sales s
JOIN app_traders a ON a.linked_trader_id = s.trader_id
JOIN orders o ON o.trader_id = a.id AND o.batch_id = s.batch_id
WHERE s.order_id IS NULL
  AND s.app_trader_id IS NULL
  AND o.status IN ('CONFIRMED', 'REVERSED')
  AND o.total_amount = s.value
ORDER BY s.id, o.order_id;
```

The void handler refuses an unlinked legacy-trader sale whenever any confirmed
order exists for the same batch and linked trader. Verify which order/sale
pair is genuine (including duplicate-amount orders) before reconciling.

### 3. Missing / unbalanced / multi-group original sale postings

```sql
SELECT s.id AS sale_id, s.value,
       COUNT(le.entry_id) AS entry_count,
       COUNT(DISTINCT le.txn_group_id) AS group_count,
       COALESCE(SUM(le.debit), 0) AS total_debit,
       COALESCE(SUM(le.credit), 0) AS total_credit
FROM batch_sales s
LEFT JOIN ledger_entries le
       ON le.reference_table = 'batch_sales' AND le.reference_id = s.id
WHERE NOT EXISTS (SELECT 1 FROM batch_sale_voids v WHERE v.sale_id = s.id)
GROUP BY s.id, s.value
HAVING COUNT(le.entry_id) = 0
    OR COUNT(DISTINCT le.txn_group_id) <> 1
    OR COALESCE(SUM(le.debit), 0) <> s.value
    OR COALESCE(SUM(le.credit), 0) <> s.value;
```

### 4. Multiple or mismatched linked manual app debits

```sql
SELECT t.batch_sale_id, t.trader_id, t.type, t.amount,
       s.app_trader_id, s.value, t.order_id
FROM trader_ledger_entries t
JOIN batch_sales s ON s.id = t.batch_sale_id
WHERE t.batch_sale_id IS NOT NULL
ORDER BY t.batch_sale_id, t.id;
```

Each active direct receivable sale should have exactly one `debit` with the
same trader and sale value, or one `debit` + one `reversal` if already voided.
Order-linked sales must have no rows with `batch_sale_id`.

### 5. Closure summary consistency after voiding

```sql
SELECT batch_id, COUNT(*) FROM batch_closure_summary GROUP BY 1 HAVING COUNT(*) > 1;

SELECT bcs.batch_id, bcs.revenue,
       COALESCE((
           SELECT SUM(s.value) FROM batch_sales s
           WHERE s.batch_id = bcs.batch_id
             AND NOT EXISTS (SELECT 1 FROM batch_sale_voids v WHERE v.sale_id = s.id)
       ), 0) AS active_sales
FROM batch_closure_summary bcs
WHERE bcs.revenue <> COALESCE((
           SELECT SUM(s.value) FROM batch_sales s
           WHERE s.batch_id = bcs.batch_id
             AND NOT EXISTS (SELECT 1 FROM batch_sale_voids v WHERE v.sale_id = s.id)
       ), 0);
```

A void requires closure `revenue >= sale.value` and rejects multiple summaries.
Pre-existing cached account-balance drift is not repaired by a void; compare
`ledger_accounts.current_balance` with journal totals if reports disagree.

## Limitations

- No historical backfill: pre-existing direct app sales without
  `trader_ledger_entries.batch_sale_id` and pre-04 order sales without
  `batch_sales.order_id` cannot be voided until reconciled.
- Void restores `batch_closure_summary.available_chicken_count` (the row the
  sale writer decremented). It does not change `batches.current_bird_count`,
  matching the existing sale write path.
- The void endpoint cannot prove a hand-edited closure summary originally
  included a given sale beyond `revenue >= sale.value`; inconsistencies fail
  closed or require reconciliation.
- Stored `metric_snapshots` are not automatically refreshed by the void
  endpoint (matching existing sale write handlers). Refresh affected periods
  through the existing metrics refresh/backfill path after voiding if historical
  dashboard snapshots must move.
- Clients outside this web frontend (mobile apps) must map the new
  `REVERSED` order status and unknown `reversal` ledger entry type gracefully
  before/with deployment.
- No live-database or production verification was run for this change.
