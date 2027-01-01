# Important Invariants

> Candidates discovered from code and schema structure. Each one is marked
> **needs verification** until its SQL check has been run against the live
> database. Only keep invariants that hold; record failures as debugging notes.

## INV-1 — Ledger entries balance per transaction group

**Statement:** For every `ledger_entries.txn_group_id`, total debits equal total credits.

**Evidence:** `src/handlers/traders.rs`, `src/handlers/batch_sales.rs`, `src/handlers/purchases.rs` write paired entries per transaction.

**Verification SQL:**

```sql
SELECT txn_group_id
FROM ledger_entries
GROUP BY txn_group_id
HAVING SUM(COALESCE(debit, 0)) <> SUM(COALESCE(credit, 0));
```

**Status:** verified 2026-09-18 — query returned zero rows against the live database.

## INV-2 — Inventory equals receipts minus allocations plus returns

**Statement:** `inventory.current_qty` matches the movement history.

**Evidence:** `stock_receipts`, `batch_allocation_lines`, `stock_returns`, `inventory_movements`.

**Verification SQL:**

```sql
SELECT i.item_code,
       i.current_qty,
       COALESCE(r.received, 0) - COALESCE(a.allocated, 0) + COALESCE(s.returned, 0) AS computed
FROM inventory i
LEFT JOIN (SELECT item_code, SUM(received_qty) AS received FROM stock_receipts GROUP BY item_code) r USING (item_code)
LEFT JOIN (SELECT sr.item_code, SUM(bal.qty) AS allocated
           FROM batch_allocation_lines bal JOIN stock_receipts sr ON sr.lot_id = bal.lot_id
           GROUP BY sr.item_code) a USING (item_code)
LEFT JOIN (SELECT sr.item_code, SUM(srt.return_qty) AS returned
           FROM stock_returns srt JOIN batch_allocation_lines bal ON bal.allocation_line_id = srt.allocation_line_id
           JOIN stock_receipts sr ON sr.lot_id = bal.lot_id
           GROUP BY sr.item_code) s USING (item_code)
WHERE i.current_qty <> COALESCE(r.received, 0) - COALESCE(a.allocated, 0) + COALESCE(s.returned, 0);
```

**Status:** verified 2026-09-18 — query returned zero rows against the live database.
Re-verified 2026-10-10 after the stock-return pricing: zero rows.

## INV-3 — Batch closure revenue equals recorded sales

**Statement:** `batch_closure_summary.revenue` equals the sum of active (non-voided) `batch_sales.value` for the batch.

**Evidence:** `src/handlers/metrics.rs`, commit `be79691` (closure revenue computed from recorded sales).

**Verification SQL:**

```sql
SELECT bcs.batch_id, bcs.revenue, s.total
FROM batch_closure_summary bcs
JOIN (
    SELECT bs.batch_id, SUM(bs.value) AS total
    FROM batch_sales bs
    WHERE NOT EXISTS (SELECT 1 FROM batch_sale_voids v WHERE v.sale_id = bs.id)
    GROUP BY bs.batch_id
) s USING (batch_id)
WHERE bcs.revenue <> s.total;
```

**Status:** verified 2026-09-18 — query returned zero rows against the live database.

## INV-4 — Trader amount due formula

**Statement:** `amount_due = SUM(active non-voided batch_sales.value WHERE payment_type='RECEIVABLE') − SUM(trader_payments.amount)`. Payments are preserved on void, so a paid-then-voided sale leaves a negative due (available credit).

**Evidence:** `src/handlers/fetch_all.rs` (`get_traders_handler`).

**Verification SQL:**

```sql
SELECT t.trader_id,
       COALESCE(s.total, 0) - COALESCE(p.paid, 0) AS amount_due
FROM traders t
LEFT JOIN (
    SELECT bs.trader_id, SUM(bs.value) AS total
    FROM batch_sales bs
    WHERE bs.payment_type = 'RECEIVABLE'
      AND NOT EXISTS (SELECT 1 FROM batch_sale_voids v WHERE v.sale_id = bs.id)
    GROUP BY bs.trader_id
) s USING (trader_id)
LEFT JOIN (SELECT trader_id, SUM(amount) AS paid FROM trader_payments GROUP BY trader_id) p USING (trader_id);
```

**Status:** verified 2026-09-18 — formula matches `get_traders_handler`; the query
returns the live per-trader balances (they change as payments are recorded, so do
not hardcode sample values).

## INV-5 — Stock returns never exceed their allocation line

**Statement:** For every `batch_allocation_lines` row, `SUM(stock_returns.return_qty)`
is at most `qty`, and `stock_returns.batch_id` equals the line's `batch_id`. The
create endpoint enforces both (`src/handlers/batch_requirements.rs`,
`process_stock_return`); the delete endpoint refuses to reverse a return whose
quantity is no longer available in the lot.

**Evidence:** `src/handlers/batch_requirements.rs` (cumulative cap + batch check),
`src/handlers/fetch_by_id.rs` (`get_returnable_allocation_lines_handler`).

**Verification SQL:**

```sql
SELECT bal.allocation_line_id,
       bal.batch_id,
       bal.qty AS allocated_qty,
       COALESCE(SUM(sr.return_qty), 0) AS returned_qty
FROM batch_allocation_lines bal
LEFT JOIN stock_returns sr ON sr.allocation_line_id = bal.allocation_line_id
GROUP BY bal.allocation_line_id, bal.batch_id, bal.qty
HAVING COALESCE(SUM(sr.return_qty), 0) > bal.qty;

SELECT sr.return_id
FROM stock_returns sr
JOIN batch_allocation_lines bal ON bal.allocation_line_id = sr.allocation_line_id
WHERE bal.batch_id IS NOT NULL
  AND sr.batch_id <> bal.batch_id;
```

**Status:** verified 2026-10-10 — both queries returned zero rows after correcting
two historical over-returns (return 3 on line 48 and return 6 on line 55).

## INV-6 — Issued forecasts and their scores never change

**Statement:** A published `forecast_batches` row, every `forecast_predictions`
row and every `forecast_evaluations` row keeps the values it was written with.
Corrections append an evaluation revision; they never edit issued evidence.
Every score-eligible cohort carries all four models at the same actual revision.

**Evidence:** `forecast_ledger_schema_additions.sql` (`forecast_append_only`,
`forecast_batch_guard`, `forecast_prediction_guard`), the views
`forecast_evaluation_current` / `forecast_score_rows`, and
`chicken_price_forecast/forecast_ledger/store.py`.

**Verification SQL:**

```sql
-- a published batch must stay published and keep its publication time
SELECT id, status, published_at
FROM forecast_batches
WHERE status = 'published' AND published_at IS NULL;

-- official batches must be unique per protocol and origin day
SELECT protocol_id, origin_date, count(*)
FROM forecast_batches
WHERE kind = 'official'
GROUP BY protocol_id, origin_date
HAVING count(*) > 1;

-- every score-eligible cohort has four models on one revision
SELECT batch_id, target_date, count(*), count(DISTINCT actual_revision)
FROM forecast_evaluation_current
GROUP BY batch_id, target_date
HAVING count(*) > 4 OR count(DISTINCT actual_revision) > 1;
```

**Status:** verified 2026-11-04 — the guards were exercised in a rolled-back
transaction (mutation attempts raised) and all three queries returned zero rows
against the live, empty ledger.

## INV-7 — A depleted lot relieves exactly what it cost

**Statement:** For every `stock_receipts` row with `remaining_qty = 0`, the value
relieved by its allocation lines equals the purchase's `total_cost` plus the value
put back by returns. Inventory is relieved by *value*, not by
`qty * stock_receipts.unit_cost`: chick bills are quoted as a rupee total over a
bird count, so the stored 2-dp rate is only an approximation and multiplying it
out leaves a rounding stub behind on every lot.

**Evidence:** `src/handlers/lot_valuation.rs` (`relieve_lot`,
`return_value_for_line`), used by `src/handlers/batch_requirements.rs` and
`src/handlers/batches.rs`. Historical lots were repointed by
`inventory_value_rounding_repair.sql`.

**Verification SQL:**

```sql
SELECT
    sr.lot_id,
    p.total_cost AS purchased,
    COALESCE((SELECT SUM(line_value) FROM batch_allocation_lines WHERE lot_id = sr.lot_id), 0) AS relieved,
    COALESCE((SELECT SUM(srt.return_value)
              FROM stock_returns srt
              JOIN batch_allocation_lines bal ON bal.allocation_line_id = srt.allocation_line_id
              WHERE bal.lot_id = sr.lot_id), 0) AS returned
FROM stock_receipts sr
    JOIN purchases p ON p.purchase_id = sr.purchase_id
WHERE sr.remaining_qty = 0
  AND ROUND(COALESCE((SELECT SUM(line_value) FROM batch_allocation_lines WHERE lot_id = sr.lot_id), 0), 2)
      <> ROUND(p.total_cost + COALESCE((SELECT SUM(srt.return_value)
                                        FROM stock_returns srt
                                        JOIN batch_allocation_lines bal ON bal.allocation_line_id = srt.allocation_line_id
                                        WHERE bal.lot_id = sr.lot_id), 0), 2);
```

**Status:** verified 2026-11-04 — query returned zero rows after the repair.
Before the repair all 15 chick lots with a rounding residual showed up here, and
`inventory-chicks` (104) read -8.86 with no birds in stock.

## How to add an invariant

1. State it in one sentence and cite the evidence (file path or commit).
2. Include a verification query that returns offending rows.
3. Run it; record the result and the date; only then mark it verified.

## INV-8 — A sale is voided at most once with a linked reversal

**Statement:** Every `batch_sale_voids` row has one non-blank reason, an admin
actor and timestamp, references one sale (`sale_id` unique), and owns exactly
one balanced inverse journal group. Active totals exclude voided sales while
the original sale, journal, trader-ledger debits and payments remain. A linked
confirmed order becomes `REVERSED` and keeps its original order debit in app
statements plus a compensating reversal on the void date; a direct app
receivable debit gets one linked `reversal` trader-ledger row. New direct sales
carry `sale_origin = 'DIRECT'`; pre-cutover rows with NULL origin/order links
fail closed (`409`). Voiding does not modify or delete payments and never uses
heuristic matching.

**Evidence:** `batch_sale_voids_schema_additions.sql`,
`src/handlers/batch_sales.rs` (`void_batch_sale`, `plan_ledger_reversal`),
migration/docs `database/history/2027-01-01-batch-sale-voids.md`.

**Verification SQL:**

```sql
-- one void per sale and no blank reason
SELECT sale_id, COUNT(*)
FROM batch_sale_voids
GROUP BY sale_id
HAVING COUNT(*) > 1 OR bool_or(btrim(reason) = '');

-- every void's inverse journal group balances
SELECT v.void_id, v.txn_group_id
FROM batch_sale_voids v
LEFT JOIN ledger_entries le
       ON le.reference_table = 'batch_sale_voids' AND le.reference_id = v.void_id
GROUP BY v.void_id, v.txn_group_id
HAVING COUNT(le.entry_id) = 0
    OR COALESCE(SUM(le.debit), 0) <> COALESCE(SUM(le.credit), 0);

-- no linked manual debit survives without its reversal for a voided direct sale
SELECT t.batch_sale_id
FROM trader_ledger_entries t
JOIN batch_sale_voids v ON v.sale_id = t.batch_sale_id
WHERE t.type = 'debit'
  AND NOT EXISTS (
      SELECT 1 FROM trader_ledger_entries r
      WHERE r.batch_sale_id = t.batch_sale_id AND r.type = 'reversal'
  );
```

**Status:** implemented offline with unit tests; not yet verified against live
data (no live database access in this task). Reconciliation queries for legacy
or ambiguous rows are in `database/history/2027-01-01-batch-sale-voids.md`.

## INV-9 — Batch bird balance matches append-only ledger

**Statement:** For every reconciled batch, `batches.current_bird_count` equals
the sum of signed `batch_bird_movements.qty_change` (including any non-zero
`opening`/`initial` movement), never goes negative, and each source has at most
one movement of a given type.

**Evidence:** `src/handlers/bird_ledger.rs`, `batch_bird_ledger_schema_additions.sql`.

**Verification SQL:**

```sql
SELECT b.batch_id, b.current_bird_count, COALESCE(m.ledger_net, 0) AS ledger_net
FROM batches b
LEFT JOIN (
    SELECT batch_id, SUM(qty_change) AS ledger_net
    FROM batch_bird_movements
    GROUP BY batch_id
) m ON m.batch_id = b.batch_id
WHERE b.bird_ledger_reconciled_at IS NOT NULL
  AND b.current_bird_count <> COALESCE(m.ledger_net, 0);

SELECT batch_id FROM batches WHERE current_bird_count < 0;
```

**Status:** needs verification — run after applying the additive migration and
reconciling existing batches in a maintenance window.
