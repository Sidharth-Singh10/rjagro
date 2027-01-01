-- Read-only. Explicit links take precedence. Unlinked candidates are for
-- review only: never infer a replacement weight from quantity alone.
WITH candidates AS (
    SELECT s.id AS sale_id, s.batch_id, s.order_id, s.sale_origin,
           s.avg_weight AS stored_kg, s.quantity, s.rate, s.value,
           o.order_id AS candidate_order, o.actual_weight AS order_kg,
           o.confirmed_at - s.created_at AS time_difference,
           count(o.order_id) OVER (PARTITION BY s.id) AS matches
    FROM public.batch_sales s
    LEFT JOIN public.orders o ON o.status = 'CONFIRMED' AND (
        s.order_id = o.order_id OR (
            s.order_id IS NULL AND s.sale_origin IS NULL
            AND s.batch_id = o.batch_id AND s.quantity = o.actual_birds
            AND s.rate = o.entry_rate AND s.value = o.total_amount
            AND s.created_at BETWEEN o.confirmed_at - interval '1 second'
                                  AND o.confirmed_at + interval '1 second'
            AND (s.app_trader_id = o.trader_id OR (
                s.app_trader_id IS NULL AND EXISTS (
                    SELECT FROM public.app_traders a
                    WHERE a.id = o.trader_id AND a.linked_trader_id = s.trader_id
                )
            ))
        )
    )
    WHERE NOT EXISTS (SELECT FROM public.batch_sale_voids v WHERE v.sale_id = s.id)
)
SELECT * FROM candidates
WHERE round(stored_kg * rate, 2) IS DISTINCT FROM value
   OR (candidate_order IS NOT NULL AND stored_kg IS DISTINCT FROM order_kg)
   OR ((order_id IS NOT NULL OR sale_origin = 'ORDER') AND matches = 0)
   OR matches > 1
ORDER BY sale_id, candidate_order;
