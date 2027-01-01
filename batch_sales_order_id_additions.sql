-- =============================================================================
-- Link supervisor-closed orders to their batch_sales row
-- Apply AFTER running rjagro_schema_backup.sql on a fresh database.
-- This script is idempotent — safe to run multiple times.
-- =============================================================================
--
-- Rollout:
--   1. Run this file before deploying the API that writes batch_sales.order_id.
--      Older API versions keep working because the column is nullable.
--   2. Deploy the updated API (supervisor order close writes order_id; direct
--      and historical batch sales leave it NULL).
--   3. Do not backfill order_id for historical or direct sales. Existing rows
--      stay unlinked by design.
--
-- The partial unique index permits any number of unlinked (NULL) direct and
-- historic sales while rejecting a second sale for the same order.

ALTER TABLE public.batch_sales
    ADD COLUMN IF NOT EXISTS order_id integer;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
        FROM pg_constraint
        WHERE conname = 'fk_batch_sales_order_id'
          AND conrelid = 'public.batch_sales'::regclass
    ) THEN
        ALTER TABLE public.batch_sales
            ADD CONSTRAINT fk_batch_sales_order_id
            FOREIGN KEY (order_id) REFERENCES public.orders(order_id)
            ON UPDATE NO ACTION
            ON DELETE RESTRICT;
    END IF;
END $$;

CREATE UNIQUE INDEX IF NOT EXISTS uq_batch_sales_order_id
    ON public.batch_sales (order_id)
    WHERE order_id IS NOT NULL;
