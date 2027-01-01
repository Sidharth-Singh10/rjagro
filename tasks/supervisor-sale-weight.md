# Supervisor sales show weight per bird under Total Weight

**Status:** Fixed locally for new sales; historical correction awaiting approval · **Observed:** 28 December 2026 · **Batch:** 20 · **Sale:** #105 (DC101)

## Reproduce

Open batch 20 → Sales and find sale #105. Compare it with confirmed order
`INQ-20261227-0001` (order ID 1).

| Field | Expected | Shown in Sales |
| --- | ---: | ---: |
| Quantity | 301 birds | 301 birds |
| Total Weight | 645.75 kg | 2.1453488372093023255813953488 kg |
| Rate | ₹109/kg | ₹109/kg |
| Total Value | ₹70,386.75 | ₹70,386.75 |

The order and sale match on trader, batch, bird count, rate and amount.
Their timestamps are less than a millisecond apart. Sale #105 has null
`order_id`, `app_trader_id` and `sale_origin`, so this match is inferred.

## Why the amount is correct

The old [supervisor handler](../src/handlers/supervisor_app.rs) calculated two
values independently:

- `batch_sales.value` = total kg × rate = 645.75 × 109 = **₹70,386.75**.
- `batch_sales.avg_weight` = total kg ÷ birds = 645.75 ÷ 301 ≈ **2.14535 kg per bird**.

Despite the column name, the [manual sale handler](../src/handlers/batch_sales.rs)
stores total kilograms in `avg_weight`. The [sales table](../rjagro_frontend/app/components/batch_details/tabs/sales_view/list.tsx)
displays `avg_weight` as Total Weight and reads Total Value directly from `value`.
Rounding the displayed weight would leave the unit error in place.

## Reporting impact

The [FCR calculation](../src/handlers/aggregates.rs) divides feed kg by
`SUM(bs.avg_weight)`. Any sum including #105 understates weight by about
**643.60 kg**, inflating feed conversion ratio (FCR) for positive feed usage.
The 1 January 2027 read-only audit flagged only #105 among 112 sales.

## Fix and verification — 1 January 2027

Supervisor closes now store the final `actual_weight` unchanged, including
corrections at confirmation. The regression test reproduced the original
per-bird result, then verified both sale paths store 645.75 kg and ₹70,386.75
each (1,291.50 kg combined). All 117 backend tests passed with PostgreSQL enabled.

The [read-only audit](audit-sale-weights.sql) found one candidate for #105:
order #1, confirmed 159 microseconds after the sale. This is an inferred match.
The [guarded repair](repair-sale-105.sql) changes only #105's weight. It leaves
the original cash classification, linkage, stock, value and journal intact.

On a restored backup, the batch FCR query returned 9,700 kg net feed and
5,374.19535 kg sold before repair (FCR 1.80). After repair it returned
6,017.80 kg sold (+643.60465 kg, FCR 1.61). All journal rows had the same
checksum, a second run was a no-op and the audit returned no anomalies.

Production remains unchanged. After approval, take a fresh backup and preview
with `psql -X -f tasks/repair-sale-105.sql` (rolls back). To commit, add
`-v apply_sale_105=on` before `-f`. Re-run the audit and refresh the affected
snapshots via the admin `POST /insert/metrics/refresh` endpoint, once each with
`{"period_type":"day","from":"2026-12-28","to":"2026-12-28"}` and
`{"period_type":"month","from":"2026-12","to":"2026-12"}`.
