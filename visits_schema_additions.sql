-- Additive only. Never infer opening balances or backfill missing observations.
DO $visits$
BEGIN
    CREATE TABLE IF NOT EXISTS batch_visits (
        request_id uuid PRIMARY KEY,
        batch_id integer NOT NULL REFERENCES batches(batch_id),
        actor_id integer NOT NULL REFERENCES users(user_id),
        submitted_at timestamptz NOT NULL DEFAULT now(),
        observations jsonb NOT NULL
    );
    CREATE INDEX IF NOT EXISTS batch_visits_by_batch ON batch_visits(batch_id, submitted_at);
    CREATE TABLE IF NOT EXISTS batch_daily_records (
        batch_id integer NOT NULL REFERENCES batches(batch_id),
        record_date date NOT NULL,
        visit_id uuid NOT NULL REFERENCES batch_visits(request_id),
        version integer NOT NULL DEFAULT 1,
        feed_kg numeric(10,2) NOT NULL CHECK (feed_kg >= 0),
        weight_g integer CHECK (weight_g > 0),
        notes text NOT NULL,
        mortality_id integer UNIQUE REFERENCES bird_count_history(record_id),
        PRIMARY KEY (batch_id, record_date)
    );
    CREATE TABLE IF NOT EXISTS visit_feed_requests (
        request_id uuid PRIMARY KEY,
        requirement_id integer NOT NULL UNIQUE REFERENCES batch_requirements(requirement_id),
        delivery_date date NOT NULL,
        reported_at timestamptz NOT NULL DEFAULT now()
    );
    CREATE TABLE IF NOT EXISTS growth_standards (
        age integer PRIMARY KEY CHECK (age > 0),
        feed_g integer NOT NULL CHECK (feed_g > 0),
        weight_g integer CHECK (weight_g > 0)
    );
    INSERT INTO growth_standards (age, feed_g, weight_g)
    SELECT ordinality, feed, weight
    FROM unnest(
        ARRAY[13,17,20,24,28,32,36,39,44,49,54,59,65,70,73,76,79,81,83,88,95,103,109,113,119,124,129,138,144,152,158,164,173,180,185,194,198,202,204,205,209,210,210,210,210,210,210,210,210],
        ARRAY[55,69,85,108,130,165,200,230,255,295,330,375,430,500,550,610,660,720,780,835,900,960,1030,1100,1170,1240,1320,1400,1470,1540,1625,1720,1825,1930,2050,2140,2225,2355,2470,2585,2675,2750,2815,2885,2960,3040,3125,3210,3300]
    ) WITH ORDINALITY AS targets(feed, weight, ordinality)
    ON CONFLICT (age) DO UPDATE SET weight_g = EXCLUDED.weight_g
    WHERE growth_standards.age IN (25, 47) AND growth_standards.weight_g IS NULL;
END
$visits$;
