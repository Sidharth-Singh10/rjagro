-- =============================================================================
-- Issue 05 — audited sale voids: tables, links and guard columns
--
-- Prerequisites:
--   1. Issue 04 migration has added batch_sales.order_id (nullable, unique FK
--      to orders). This migration deliberately does NOT create/duplicate that
--      column or constraint; it only verifies that 04 is already present.
--   2. batch_sale_voids_enum_additions.sql has been applied in its own
--      transaction (REVERSED order status and reversal ledger entry type).
--
-- This migration is additive and idempotent. It does not backfill or rewrite
-- historical rows. Legacy unlinked sales remain present and are rejected by
-- the void endpoint until reconciled (see database/history/2027-01-01-batch-sale-voids.md).
-- =============================================================================

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1
        FROM information_schema.columns
        WHERE table_schema = 'public'
          AND table_name = 'batch_sales'
          AND column_name = 'order_id'
    ) THEN
        RAISE EXCEPTION
            'batch_sales.order_id is missing: apply the issue 04 migration before batch_sale_voids_schema_additions.sql';
    END IF;
END $$;

-- -----------------------------------------------------------------------------
-- Explicit provenance for new sales. Historical rows stay NULL (unknown) and
-- are refused by the void endpoint until reconciled; no historical backfill.
-- -----------------------------------------------------------------------------
ALTER TABLE public.batch_sales
    ADD COLUMN IF NOT EXISTS sale_origin character varying(20);

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'batch_sales_sale_origin_check'
    ) THEN
        ALTER TABLE public.batch_sales
            ADD CONSTRAINT batch_sales_sale_origin_check
            CHECK (sale_origin IS NULL OR sale_origin IN ('DIRECT', 'ORDER'));
    END IF;
END $$;

-- -----------------------------------------------------------------------------
-- Immutable void record: one row per voided sale.
-- -----------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS public.batch_sale_voids (
    void_id serial PRIMARY KEY,
    sale_id integer NOT NULL,
    reason text NOT NULL,
    voided_by integer NOT NULL,
    voided_at timestamp with time zone NOT NULL DEFAULT now(),
    txn_group_id uuid NOT NULL,
    CONSTRAINT batch_sale_voids_reason_nonblank CHECK (btrim(reason) <> '')
);

CREATE UNIQUE INDEX IF NOT EXISTS uq_batch_sale_voids_sale_id
    ON public.batch_sale_voids (sale_id);
CREATE UNIQUE INDEX IF NOT EXISTS uq_batch_sale_voids_txn_group_id
    ON public.batch_sale_voids (txn_group_id);
CREATE INDEX IF NOT EXISTS idx_batch_sale_voids_voided_at
    ON public.batch_sale_voids (voided_at);

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'fk_batch_sale_voids_sale'
    ) THEN
        ALTER TABLE public.batch_sale_voids
            ADD CONSTRAINT fk_batch_sale_voids_sale
            FOREIGN KEY (sale_id) REFERENCES public.batch_sales(id)
            ON DELETE RESTRICT;
    END IF;
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint WHERE conname = 'fk_batch_sale_voids_voided_by'
    ) THEN
        ALTER TABLE public.batch_sale_voids
            ADD CONSTRAINT fk_batch_sale_voids_voided_by
            FOREIGN KEY (voided_by) REFERENCES public.users(user_id)
            ON DELETE RESTRICT;
    END IF;
END $$;

-- -----------------------------------------------------------------------------
-- Explicit sale link for direct web manual app-ledger entries.
-- Debits and their compensating reversal rows point at the batch sale.
-- -----------------------------------------------------------------------------
ALTER TABLE public.trader_ledger_entries
    ADD COLUMN IF NOT EXISTS batch_sale_id integer;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'fk_trader_ledger_entries_batch_sale_id'
    ) THEN
        ALTER TABLE public.trader_ledger_entries
            ADD CONSTRAINT fk_trader_ledger_entries_batch_sale_id
            FOREIGN KEY (batch_sale_id) REFERENCES public.batch_sales(id)
            ON DELETE RESTRICT;
    END IF;
END $$;

-- At most one debit and one reversal row per sale. Payments stay unlinked
-- (batch_sale_id IS NULL) so they survive voids as available credit.
CREATE UNIQUE INDEX IF NOT EXISTS uq_trader_ledger_entries_sale_type
    ON public.trader_ledger_entries (batch_sale_id, type)
    WHERE batch_sale_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_trader_ledger_entries_batch_sale_id
    ON public.trader_ledger_entries (batch_sale_id)
    WHERE batch_sale_id IS NOT NULL;
