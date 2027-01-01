-- =============================================================================
-- Database-backed payment idempotency (Issue 06 Option B)
-- Apply BEFORE deploying the backend that requires idempotency_key.
-- This script is idempotent and only adds a new table + indexes; existing
-- payment/ledger history is not rewritten or deleted.
-- =============================================================================

CREATE TABLE IF NOT EXISTS payment_idempotency_keys (
    id               uuid NOT NULL,
    actor_id         integer NOT NULL,
    endpoint         varchar(100) NOT NULL,
    idempotency_key  uuid NOT NULL,
    trader_id        integer NOT NULL,
    request_hash     char(64) NOT NULL,
    response_status  integer NOT NULL DEFAULT 0,
    result_id        integer,
    created_at       timestamp with time zone DEFAULT CURRENT_TIMESTAMP NOT NULL,
    completed_at     timestamp with time zone
);

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'payment_idempotency_keys_pkey'
    ) THEN
        ALTER TABLE ONLY payment_idempotency_keys
            ADD CONSTRAINT payment_idempotency_keys_pkey PRIMARY KEY (id);
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'payment_idempotency_actor_endpoint_key_key'
    ) THEN
        ALTER TABLE ONLY payment_idempotency_keys
            ADD CONSTRAINT payment_idempotency_actor_endpoint_key_key
            UNIQUE (actor_id, endpoint, idempotency_key);
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'payment_idempotency_key_not_nil'
    ) THEN
        ALTER TABLE ONLY payment_idempotency_keys
            ADD CONSTRAINT payment_idempotency_key_not_nil
            CHECK (idempotency_key <> '00000000-0000-0000-0000-000000000000'::uuid);
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'payment_idempotency_response_hash_len'
    ) THEN
        ALTER TABLE ONLY payment_idempotency_keys
            ADD CONSTRAINT payment_idempotency_response_hash_len
            CHECK (char_length(request_hash) = 64);
    END IF;

    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'payment_idempotency_result_positive'
    ) THEN
        ALTER TABLE ONLY payment_idempotency_keys
            ADD CONSTRAINT payment_idempotency_result_positive
            CHECK (result_id IS NULL OR result_id > 0);
    END IF;
END $$;

-- Supports lookup/audit by actor and trader without changing the uniqueness scope.
CREATE INDEX IF NOT EXISTS idx_payment_idempotency_actor_trader_created
    ON payment_idempotency_keys (actor_id, trader_id, created_at);

-- No foreign key to users/payment tables on purpose: idempotency history must
-- remain durable even if an actor is later removed. result_id points at the
-- endpoint-specific immutable payment row (`trader_payments.payment_id` or
-- `trader_ledger_entries.id`) used to replay the original response without
-- duplicating notes/reference/screenshot response payloads in this table.

COMMENT ON TABLE payment_idempotency_keys IS
    'Durable idempotency claims + result references for trader payment POST endpoints. Do not delete casually; rows are part of payment history.';
COMMENT ON COLUMN payment_idempotency_keys.request_hash IS
    'SHA-256 of canonical semantic request fields only; raw notes/reference/screenshot payload is not stored.';
COMMENT ON COLUMN payment_idempotency_keys.result_id IS
    'Endpoint-specific immutable payment row id used to reconstruct the original response on replay.';
