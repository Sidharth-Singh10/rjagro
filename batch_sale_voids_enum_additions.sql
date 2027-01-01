-- =============================================================================
-- Issue 05 — audited sale voids: enum additions
--
-- Run this file by itself (autocommit / separate transaction) BEFORE deploying
-- the backend that can write REVERSED orders or reversal trader-ledger rows.
-- PostgreSQL enum values added inside a transaction cannot be used until that
-- transaction commits, so enum additions are deliberately split from the
-- table/index migration in batch_sale_voids_schema_additions.sql.
-- Idempotent: safe to run more than once.
-- =============================================================================

ALTER TYPE public.order_status ADD VALUE IF NOT EXISTS 'REVERSED';

ALTER TYPE public.ledger_entry_type ADD VALUE IF NOT EXISTS 'reversal';
