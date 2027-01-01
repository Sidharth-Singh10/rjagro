# 2027-01-01 — payment_idempotency_schema_additions.sql

## Change

- Added table `payment_idempotency_keys` for durable trader-payment idempotency
  claims and result references (the original response is reconstructed from the
  immutable payment/ledger row; notes/screenshot are not duplicated here).
- Added unique constraint `payment_idempotency_actor_endpoint_key_key` on
  `(actor_id, endpoint, idempotency_key)`.
- Added checks rejecting nil keys, non-64-character request hashes and
  non-positive result ids.
- Added index `idx_payment_idempotency_actor_trader_created`.

## Reason

Issue 06 Option B: both `POST /ledger/traders/{id}/payments` and
`POST /insert/trader_payment` require a client-generated UUID
`idempotency_key`; the claim commits in the same transaction as payment and
ledger effects so concurrent retries wait and replay with zero extra writes,
conflicting payloads return 409, and committed responses survive restarts.

## Impact

Additive only. Existing trader payment, trader ledger entry, double-entry
ledger and account balance history is preserved untouched. No foreign keys to
users/payments so idempotency history survives actor deletion.

## Migration

`payment_idempotency_schema_additions.sql` (idempotent; apply before deploying
the backend that requires the key). Rollout instructions including old clients:
`PAYMENT_IDEMPOTENCY_ROLLOUT.md`.
