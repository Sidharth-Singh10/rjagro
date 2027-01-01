-- Apply after the order link and audited sale migrations, before deploying Issue 10.
CREATE TABLE IF NOT EXISTS public.credit_limit_overrides (
    sale_id integer PRIMARY KEY REFERENCES public.batch_sales(id) ON DELETE RESTRICT,
    trader_id integer NOT NULL REFERENCES public.app_traders(id),
    approved_by integer NOT NULL REFERENCES public.users(user_id),
    approved_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    reason text NOT NULL CHECK (length(btrim(reason)) BETWEEN 1 AND 500),
    credit_limit numeric NOT NULL,
    outstanding_before numeric NOT NULL,
    sale_amount numeric NOT NULL CHECK (sale_amount > 0),
    CHECK (outstanding_before + sale_amount > credit_limit)
);
