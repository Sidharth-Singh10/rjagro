-- One reviewed historical candidate, not a schema migration.
-- psql -X -f tasks/repair-sale-105.sql previews the change and rolls back.
-- Only after approval and a fresh backup: add -v apply_sale_105=on.
\set ON_ERROR_STOP on
\if :{?apply_sale_105}
\else
  \set apply_sale_105 off
\endif
BEGIN;
SET LOCAL lock_timeout = '5s';
DO $repair$
DECLARE
    sale public.batch_sales%ROWTYPE;
    confirmed public.orders%ROWTYPE;
BEGIN
    SELECT * INTO STRICT sale FROM public.batch_sales WHERE id = 105 FOR UPDATE;
    SELECT * INTO STRICT confirmed FROM public.orders WHERE order_id = 1 FOR SHARE;
    IF NOT EXISTS (
        SELECT FROM public.app_traders a
        WHERE a.id = confirmed.trader_id AND a.linked_trader_id = sale.trader_id
          AND confirmed.status = 'CONFIRMED'
          AND confirmed.inquiry_number = 'INQ-20261227-0001'
          AND confirmed.batch_id = sale.batch_id AND sale.batch_id = 20
          AND sale.item_code = 'DC101' AND sale.trader_id = 13
          AND sale.order_id IS NULL AND sale.app_trader_id IS NULL AND sale.sale_origin IS NULL
          AND sale.created_at = TIMESTAMPTZ '2026-12-28 04:48:11.474810+00'
          AND abs(extract(epoch FROM confirmed.confirmed_at - sale.created_at)) < 0.001
          AND sale.quantity = confirmed.actual_birds AND sale.quantity = 301
          AND sale.rate = confirmed.entry_rate AND sale.rate = 109
          AND sale.value = confirmed.total_amount AND sale.value = 70386.75
          AND confirmed.actual_weight = 645.75
          AND confirmed.actual_weight * sale.rate = sale.value
          AND NOT EXISTS (SELECT FROM public.batch_sale_voids WHERE sale_id = sale.id)
          AND NOT EXISTS (SELECT FROM public.batch_sales WHERE order_id = confirmed.order_id)
        FOR SHARE OF a
    ) THEN
        RAISE EXCEPTION 'Sale 105 or its inferred order changed; review again';
    END IF;
    IF sale.avg_weight = confirmed.actual_weight THEN
        RAISE NOTICE 'Sale 105 already stores total kilograms';
    ELSIF sale.avg_weight = 2.1453488372093023255813953488 THEN
        UPDATE public.batch_sales SET avg_weight = confirmed.actual_weight WHERE id = sale.id;
    ELSE
        RAISE EXCEPTION 'Unexpected sale weight: %', sale.avg_weight;
    END IF;
END
$repair$;

SELECT id, quantity, avg_weight AS total_kg, rate, value
FROM public.batch_sales WHERE id = 105;
SELECT sum(s.avg_weight) AS batch_20_sold_kg
FROM public.batch_sales s
WHERE s.batch_id = 20 AND NOT EXISTS (SELECT FROM public.batch_sale_voids v WHERE v.sale_id = s.id);
\if :apply_sale_105
  COMMIT;
  \echo Refresh the day 2026-12-28 and month 2026-12 metrics after commit.
\else
  ROLLBACK;
  \echo Preview only; rolled back.
\endif
