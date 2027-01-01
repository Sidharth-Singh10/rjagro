-- One snapshot for the card list and the registers, including late approvals.
WITH clock AS (
    SELECT (now() AT TIME ZONE 'Asia/Kolkata')::date AS today
), feed AS (
    SELECT item_code, item_name, CASE WHEN lower(unit) = 'bags' THEN 50 ELSE 1 END AS factor
    FROM items WHERE item_category = 'feed' AND upper(item_name) <> 'FEED DELIVERY'
      AND lower(unit) IN ('bags','kg','kgs')
), active AS (
    SELECT b.*, today, COALESCE(f.name, farmer.name) AS farm_name,
           COALESCE(f.location, farmer.address, '') AS village,
           CASE WHEN b.status = 'closed' THEN COALESCE((b.closed_at AT TIME ZONE 'Asia/Kolkata')::date,b.end_date)
                ELSE today END AS as_of
    FROM batches b CROSS JOIN clock
    LEFT JOIN farms f USING (farm_id)
    LEFT JOIN farmers farmer ON farmer.farmer_id = b.farmer_id
    WHERE (($1::int IS NULL AND b.status IN ('open','live')) OR b.batch_id = $1)
), receipts AS (
    SELECT r.batch_id, r.requirement_id, f.item_name,
           greatest(1,coalesce(v.delivery_date,a.allocation_date,r.request_date)-b.start_date+1) AS day,
           coalesce(a.allocated_qty,r.quantity)*f.factor AS kg,
           CASE WHEN r.status='decline' THEN 'Declined'
                WHEN r.status='accept' AND a.allocation_id IS NOT NULL THEN 'Approved'
                ELSE 'Pending' END AS decision
    FROM batch_requirements r JOIN feed f USING(item_code)
    JOIN active b ON b.batch_id=r.batch_id
    LEFT JOIN visit_feed_requests v USING(requirement_id)
    LEFT JOIN batch_allocations a USING(requirement_id)
), returned AS (
    SELECT r.batch_id,greatest(1,r.return_date-b.start_date+1) AS day,sum(r.return_qty*f.factor) AS kg
    FROM stock_returns r JOIN batch_allocation_lines l USING(allocation_line_id)
    JOIN stock_receipts s USING(lot_id) JOIN feed f ON f.item_code=s.item_code
    JOIN active b ON b.batch_id=r.batch_id
    GROUP BY 1,2
), daily AS (
    SELECT d.*,d.record_date-b.start_date+1 AS day,
           count(*) OVER w AS recorded, sum(d.feed_kg) OVER w AS consumed
    FROM batch_daily_records d JOIN active b USING(batch_id)
    WINDOW w AS (PARTITION BY batch_id ORDER BY record_date)
), balances AS (
    -- Backdated approvals and returns affect every later day without rewriting observations.
    SELECT d.*, CASE WHEN d.recorded=d.day AND NOT EXISTS (
               SELECT FROM receipts r WHERE r.batch_id=d.batch_id AND r.day<=d.day AND decision='Pending'
           ) THEN coalesce((SELECT sum(kg) FROM receipts r WHERE r.batch_id=d.batch_id
                             AND r.day<=d.day AND decision='Approved'),0)
                - coalesce((SELECT sum(kg) FROM returned r WHERE r.batch_id=d.batch_id AND r.day<=d.day),0)
                - d.consumed END AS balance
    FROM daily d
), targets AS (
    SELECT age, feed_g, weight_g, sum(feed_g) OVER (ORDER BY age) AS cumulative
    FROM growth_standards
)
SELECT jsonb_build_object(
    'today', (SELECT today FROM clock),
    'items', (SELECT coalesce(jsonb_agg(jsonb_build_object(
        'code',item_code,'name',item_name,'factor',factor) ORDER BY item_code),'[]') FROM feed),
    'standards', (SELECT jsonb_agg(jsonb_build_object(
        'grams',feed_g,'weight',weight_g,'cumulative',cumulative,
        'fcr',cumulative::numeric/weight_g) ORDER BY age) FROM targets),
    'batches', coalesce(jsonb_agg(jsonb_build_object(
        'id',b.batch_id,'name',b.farm_name,'village',b.village,'status',initcap(b.status::text),
        'start',b.start_date,'initial',b.initial_bird_count,'current',b.current_bird_count,
        'reconciled',b.bird_ledger_reconciled_at IS NOT NULL AND b.bird_ledger_opening_count IS NOT NULL,
        'age',greatest(0,b.as_of-b.start_date+1),
        'lastVisit',(SELECT max((submitted_at AT TIME ZONE 'Asia/Kolkata')::date)-b.start_date+1
                     FROM batch_visits WHERE batch_id=b.batch_id),
        'entries',coalesce((SELECT jsonb_object_agg(d.record_date-b.start_date+1,jsonb_build_object(
            'feed',d.feed_kg,'weight',d.weight_g,'notes',d.notes,'version',d.version,'balance',d.balance,
            'deaths',coalesce(h.deaths,0)))
            FROM balances d LEFT JOIN bird_count_history h ON h.record_id=d.mortality_id
            WHERE d.batch_id=b.batch_id),'{}'),
        'legacy',coalesce((SELECT jsonb_object_agg(day,n) FROM (
            SELECT h.record_date-b.start_date+1 AS day,sum(h.deaths) AS n
            FROM bird_count_history h WHERE h.batch_id=b.batch_id AND h.deaths>0
            AND NOT EXISTS (SELECT FROM batch_daily_records d WHERE d.mortality_id=h.record_id)
            GROUP BY h.record_date) x),'{}'),
        'adjustments',coalesce((SELECT jsonb_object_agg(day,n) FROM (
            SELECT movement_date-b.start_date+1 AS day,sum(qty_change) AS n
            FROM batch_bird_movements WHERE batch_id=b.batch_id
            AND movement_type IN ('addition','addition_reversal','stock_return','stock_return_reversal','chick_allocation')
            GROUP BY movement_date) x),'{}'),
        'sales',coalesce((SELECT jsonb_object_agg(day,jsonb_build_object('count',birds,'kg',kg)) FROM (
            SELECT s.sale_date-b.start_date+1 AS day,sum(s.quantity) AS birds,sum(s.avg_weight) AS kg
            FROM batch_sales s WHERE s.batch_id=b.batch_id
            AND NOT EXISTS (SELECT FROM batch_sale_voids v WHERE v.sale_id=s.id)
            GROUP BY s.sale_date) x),'{}'),
        'receipts',coalesce((SELECT jsonb_agg(jsonb_build_object(
            'day',day,'type',item_name,'kg',kg,'status',decision) ORDER BY requirement_id)
            FROM receipts r WHERE r.batch_id=b.batch_id),'[]'),
        'returns',coalesce((SELECT jsonb_object_agg(day,kg) FROM returned r WHERE r.batch_id=b.batch_id),'{}')
    ) ORDER BY b.batch_id DESC),'[]')
) AS data FROM active b
