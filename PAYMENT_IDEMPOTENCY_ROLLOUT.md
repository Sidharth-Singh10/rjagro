# Payment idempotency rollout (Issue 06, Option B)

Both trader payment write endpoints now require a client-generated UUID
`idempotency_key` in the JSON body:

- `POST /ledger/traders/{id}/payments` (web app traders + supervisor app)
- `POST /insert/trader_payment` (legacy web trader receipt form)

The server stores a database claim in `payment_idempotency_keys` inside the
same transaction as the payment row, shared collection journal and account
balance updates. It stores only the SHA-256 request fingerprint and the
endpoint-specific `result_id` (the immutable payment/ledger row); raw notes,
reference and screenshot payloads are **not** duplicated in the idempotency
table — replay reconstructs the original response from `result_id`. Retries
with the same authenticated actor + endpoint + key + semantic payload replay
the committed response with no extra writes; changing any semantic field
(trader, amount, mode, date, reference, notes, screenshot) under the same key
returns `409 Conflict`. A missing, malformed or nil key is rejected with
`400 Bad Request` — there is intentionally no keyless bypass. Legacy payments
also reject nonpositive amounts server-side. Claims are scoped by the JWT
subject (`sub`), endpoint and key; another user using the same UUID cannot read
or collide with someone else's payment. Both the app ledger payment path and
the legacy route keep using the shared `trader_payments` insert + collection
journal helpers.

The legacy route keeps its existing authorization policy (global auth
middleware); this change only uses the authenticated subject for the
idempotency scope and receipt actor, and does not add broader deferred #02 role
policy. The app ledger payment route preserves PR45 staff-only permissions.

## Safe database migration

1. Take a normal backup. Existing `trader_payments`, `trader_ledger_entries`,
   `ledger_entries` and account balances are **not** rewritten or deleted.
2. Apply the additive, idempotent SQL file:

   ```bash
   psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -f payment_idempotency_schema_additions.sql
   ```

   It only creates `payment_idempotency_keys` (plus its unique/check
   constraints and supporting index) if missing. Re-running it is safe.
3. Do not drop or truncate `payment_idempotency_keys` casually: rows are the
   durable payment-intent history needed to replay retries after restarts.
   It has no foreign keys to users/payments on purpose so history survives
   actor removal.

## Coordinated application rollout (old clients included)

The order matters because the new backend enforces the key while old clients
do not send it:

1. **Database first**: apply `payment_idempotency_schema_additions.sql`.
2. **Clients second**: deploy the updated web (`rjagro_frontend`) and
   supervisor app (`rjagro_supervisor`). They generate and persist a UUID per
   payment intent in localStorage keyed by authenticated actor + endpoint +
   trader + payload fingerprint, and require a real authenticated actor (no
   legacy `created_by` fallback). Identical retries reuse the same key across
   timeouts/restarts; a changed payload is blocked while any pending attempt is
   unresolved instead of silently generating a new key. Pending keys are kept
   on ambiguous failures and on 401/403/409 retry responses, released on
   definite success/validation rejection, and only discarded after an explicit
   review + confirmation checkbox (per targeted attempt; never a silent
   discard-all). Browser-storage failures/corruption fail closed with no
   payment sent and no volatile fallback key. The old backend ignores the extra
   JSON field, so this step is backward/forward compatible and can be done
   before or during the backend rollout.
3. **Backend last**: deploy the backend commit containing the idempotency
   enforcement. Any still-running old client without a key now receives
   `400 Bad Request` with no payment/ledger writes; tell users to refresh the
   web app / update the desktop app. There is no silent old-client bypass.
   Because clients keep retrying safely only with the same key, do not tell
   users to edit/re-enter after an ambiguous timeout — re-entering identical
   details reuses the stored key; use the pending-attempt discard button only
   when they truly want a separate payment.
4. **Verify**:
   - Retry a payment request with the same body/key: same response, one row
     in the payment table and ledger, one idempotency row.
   - Send the same key with a changed amount/trader/reference: `409`, no new
     writes.
   - Send without a key or with a non-UUID/nil key: `400`, no writes.
   - Confirm two different staff users can each use the same UUID without
     seeing each other's response.

## Rollback

The table is additive and can remain in place. Rolling the backend back to the
previous build makes it ignore `idempotency_key` (clients sending it still
work), but the old duplicate-payment risk returns, so roll back only with the
database backup/ops plan. Never drop the table as part of an emergency
rollback; keep it for audit and future re-enable.

## Automated tests

Rust unit tests plus the SQLite integration tests run with normal `cargo test`.
The Issue 03 PostgreSQL concurrency/deadlock regression test starts a temporary
local PostgreSQL when `TEST_DATABASE_URL` is not set. The additional
idempotency concurrency, conflict, scoping and restart replay tests run when
`PAYMENT_IDEMPOTENCY_TEST_DATABASE_URL` points at a disposable PostgreSQL
database whose name contains `test` (the harness creates/drops isolated
schemas and refuses non-test database names):

```bash
PAYMENT_IDEMPOTENCY_TEST_DATABASE_URL=postgres://user@127.0.0.1:5432/rjagro_payment_test \
  CARGO_BUILD_JOBS=2 cargo test --offline handlers::payment_idempotency -- --test-threads=4
```

Client tests (retry/restart, changed details, timeout + auth failure, targeted
discard/new, persistence failure) are committed with the clients:

```bash
cd rjagro_frontend && npm run test:idempotency
cd ../rjagro_supervisor && npm test
```

The migration file was also applied twice with `psql -v ON_ERROR_STOP=1`
against a disposable database to confirm idempotency.
