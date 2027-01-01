/**
 * Client-side payment intent idempotency helpers.
 *
 * A UUID `idempotency_key` is created once per payment intent and persisted in
 * localStorage keyed by authenticated actor + endpoint + trader + payload
 * fingerprint. Same payment details reuse the same key, including after a
 * timeout or app restart. A changed payload is blocked while any unresolved
 * pending attempt exists for that scope: the user must deliberately review and
 * discard the pending attempt(s) after checking the ledger/receipt. Ambiguous
 * failures (network/timeout/5xx/408/425/429) and auth/conflict responses
 * (401/403/409) keep the pending key; definite rejections and success release
 * it. Only the key, non-secret fingerprint and timestamp are stored — never raw
 * notes/reference/screenshot payloads.
 *
 * Persistent storage is fail-closed: if localStorage is unavailable, throws,
 * cannot persist the write, or contains corrupt state, no payment is attempted
 * and no volatile fallback key is generated.
 */

export const ENDPOINT_LEDGER_PAYMENT = "POST /ledger/traders/{id}/payments";
export const ENDPOINT_LEGACY_TRADER_PAYMENT = "POST /insert/trader_payment";

const STORAGE_PREFIX = "rjagro.paymentIntent.v1";
const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export interface PaymentIntentScope {
  actorId: string | number | null | undefined;
  endpoint: string;
  traderId: number;
}

export interface PendingPaymentIntent {
  fingerprint: string;
  createdAt: string;
}

export type PaymentIntentStorageStatus = "ok" | "unavailable" | "corrupt";

export type ReservePaymentIntentResult =
  | { status: "reserved"; idempotencyKey: string; reused: boolean }
  | { status: "pending_resolution_required"; pending: PendingPaymentIntent[] }
  | { status: "storage_error"; reason: "unavailable" | "corrupt" }
  | { status: "missing_actor" };

interface PendingIntent {
  idempotency_key: string;
  created_at: string;
}

type PendingBucket = Record<string, PendingIntent>;

type ReadBucketResult =
  | { ok: true; bucket: PendingBucket }
  | { ok: false; reason: "unavailable" | "corrupt" };

export function generateIdempotencyKey(): string {
  const cryptoApi = globalThis.crypto;
  if (cryptoApi && typeof cryptoApi.randomUUID === "function") {
    return cryptoApi.randomUUID().toLowerCase();
  }
  if (cryptoApi && typeof cryptoApi.getRandomValues === "function") {
    const bytes = new Uint8Array(16);
    cryptoApi.getRandomValues(bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0"));
    return `${hex.slice(0, 4).join("")}-${hex.slice(4, 6).join("")}-${hex.slice(6, 8).join("")}-${hex.slice(8, 10).join("")}-${hex.slice(10, 16).join("")}`;
  }
  const fallback = "xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx".replace(/[xy]/g, (c) => {
    const r = (Math.random() * 16) | 0;
    const v = c === "x" ? r : (r & 0x3) | 0x8;
    return v.toString(16);
  });
  return fallback;
}

function canonicalize(value: unknown): string {
  if (value === null || value === undefined) return "null";
  if (typeof value === "number") {
    return Number.isFinite(value) ? JSON.stringify(value) : "null";
  }
  if (typeof value !== "object") return JSON.stringify(value) ?? "null";
  if (Array.isArray(value)) {
    return `[${value.map((item) => canonicalize(item)).join(",")}]`;
  }
  const record = value as Record<string, unknown>;
  const keys = Object.keys(record)
    .filter((key) => record[key] !== undefined)
    .sort();
  return `{${keys
    .map((key) => `${JSON.stringify(key)}:${canonicalize(record[key])}`)
    .join(",")}}`;
}

/**
 * Stable, non-secret local fingerprint. It is not a security boundary: the
 * server independently hashes the payload with SHA-256 and rejects mismatches.
 */
export function paymentPayloadFingerprint(payload: Record<string, unknown>): string {
  const canonical = canonicalize(payload);
  const bytes =
    typeof TextEncoder !== "undefined"
      ? new TextEncoder().encode(canonical)
      : Uint8Array.from(Array.from(canonical).map((ch) => ch.charCodeAt(0) & 0xff));
  let hash = 0x811c9dc5;
  for (const byte of bytes) {
    hash ^= byte;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

function hasAuthenticatedActor(actorId: PaymentIntentScope["actorId"]): boolean {
  if (typeof actorId === "number") {
    return Number.isInteger(actorId) && actorId > 0;
  }
  if (typeof actorId === "string") {
    const trimmed = actorId.trim();
    return trimmed.length > 0 && trimmed !== "0" && trimmed !== "anonymous";
  }
  return false;
}

function scopeStorageKey(scope: PaymentIntentScope): string {
  const actor = String(scope.actorId).trim();
  return `${STORAGE_PREFIX}:${encodeURIComponent(actor)}:${encodeURIComponent(scope.endpoint)}:${scope.traderId}`;
}

function getStorage(): Storage | null {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
}

function readBucket(storageKey: string): ReadBucketResult {
  const storage = getStorage();
  if (!storage) return { ok: false, reason: "unavailable" };

  let raw: string | null;
  try {
    raw = storage.getItem(storageKey);
  } catch {
    return { ok: false, reason: "unavailable" };
  }
  if (raw === null) return { ok: true, bucket: {} };

  try {
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      return { ok: false, reason: "corrupt" };
    }
    const bucket: PendingBucket = {};
    for (const [fingerprint, entry] of Object.entries(parsed as Record<string, unknown>)) {
      if (!fingerprint) return { ok: false, reason: "corrupt" };
      if (!entry || typeof entry !== "object" || Array.isArray(entry)) {
        return { ok: false, reason: "corrupt" };
      }
      const candidate = entry as Partial<PendingIntent>;
      if (
        typeof candidate.idempotency_key !== "string" ||
        !UUID_RE.test(candidate.idempotency_key) ||
        typeof candidate.created_at !== "string" ||
        candidate.created_at.length === 0
      ) {
        return { ok: false, reason: "corrupt" };
      }
      bucket[fingerprint] = {
        idempotency_key: candidate.idempotency_key,
        created_at: candidate.created_at,
      };
    }
    return { ok: true, bucket };
  } catch {
    return { ok: false, reason: "corrupt" };
  }
}

function writeBucket(storageKey: string, bucket: PendingBucket): boolean {
  const storage = getStorage();
  if (!storage) return false;
  try {
    if (Object.keys(bucket).length === 0) {
      storage.removeItem(storageKey);
      return storage.getItem(storageKey) === null;
    }
    const raw = JSON.stringify(bucket);
    storage.setItem(storageKey, raw);
    return storage.getItem(storageKey) === raw;
  } catch {
    return false;
  }
}

function pendingSummary(bucket: PendingBucket): PendingPaymentIntent[] {
  return Object.entries(bucket)
    .map(([fingerprint, entry]) => ({
      fingerprint,
      createdAt: entry.created_at,
    }))
    .sort((a, b) => a.createdAt.localeCompare(b.createdAt));
}

export function getPaymentIntentStorageStatus(
  scope: PaymentIntentScope
): PaymentIntentStorageStatus {
  if (!hasAuthenticatedActor(scope.actorId)) return "ok";
  const result = readBucket(scopeStorageKey(scope));
  return result.ok ? "ok" : result.reason;
}

export function listPendingPaymentIntents(scope: PaymentIntentScope): PendingPaymentIntent[] {
  if (!hasAuthenticatedActor(scope.actorId)) return [];
  const result = readBucket(scopeStorageKey(scope));
  return result.ok ? pendingSummary(result.bucket) : [];
}

/**
 * Reuse the pending key for identical details. A different payload is blocked
 * while any pending attempt exists so it cannot silently create a new key.
 * Persistence failures are fail-closed.
 */
export function reservePaymentIntent(
  scope: PaymentIntentScope,
  fingerprint: string
): ReservePaymentIntentResult {
  if (!hasAuthenticatedActor(scope.actorId)) {
    return { status: "missing_actor" };
  }
  const storageKey = scopeStorageKey(scope);
  const read = readBucket(storageKey);
  if (!read.ok) return { status: "storage_error", reason: read.reason };

  const existing = read.bucket[fingerprint];
  if (existing) {
    return { status: "reserved", idempotencyKey: existing.idempotency_key, reused: true };
  }

  const pending = pendingSummary(read.bucket);
  if (pending.length > 0) {
    return { status: "pending_resolution_required", pending };
  }

  const idempotencyKey = generateIdempotencyKey();
  const nextBucket: PendingBucket = {
    [fingerprint]: {
      idempotency_key: idempotencyKey,
      created_at: new Date().toISOString(),
    },
  };
  if (!writeBucket(storageKey, nextBucket)) {
    return { status: "storage_error", reason: "unavailable" };
  }
  return { status: "reserved", idempotencyKey, reused: false };
}

/** Release only the matching key after definite success or definite rejection. */
export function releasePaymentIntent(scope: PaymentIntentScope, idempotencyKey: string): boolean {
  if (!hasAuthenticatedActor(scope.actorId)) return false;
  const storageKey = scopeStorageKey(scope);
  const read = readBucket(storageKey);
  if (!read.ok) return false;
  let changed = false;
  for (const [fingerprint, entry] of Object.entries(read.bucket)) {
    if (entry.idempotency_key === idempotencyKey) {
      delete read.bucket[fingerprint];
      changed = true;
    }
  }
  if (!changed) return true;
  return writeBucket(storageKey, read.bucket);
}

/**
 * Deliberately discard one specific pending attempt (call only after explicit
 * user confirmation following receipt/ledger review). Never discards silently.
 */
export function discardPendingPaymentIntent(scope: PaymentIntentScope, fingerprint: string): boolean {
  if (!hasAuthenticatedActor(scope.actorId)) return false;
  const storageKey = scopeStorageKey(scope);
  const read = readBucket(storageKey);
  if (!read.ok) return false;
  if (!(fingerprint in read.bucket)) return true;
  delete read.bucket[fingerprint];
  return writeBucket(storageKey, read.bucket);
}

function errorStatus(error: unknown): number | undefined {
  if (!error || typeof error !== "object") return undefined;
  const candidate = error as {
    status?: unknown;
    response?: { status?: unknown };
  };
  if (typeof candidate.status === "number") return candidate.status;
  if (candidate.response && typeof candidate.response.status === "number") {
    return candidate.response.status;
  }
  return undefined;
}

/**
 * True when the server may have recorded the payment despite the client not
 * receiving a definite response: network error, timeout, 5xx, 408, 425, 429,
 * or a 2xx/3xx that failed while reading the response.
 */
export function paymentFailureIsAmbiguous(error: unknown): boolean {
  const status = errorStatus(error);
  if (status === undefined) return true;
  if (status >= 200 && status < 400) return true;
  return status >= 500 || status === 408 || status === 425 || status === 429;
}

/**
 * Keep the pending key on ambiguous failures plus 401/403/409 retries so a
 * timeout followed by auth/conflict failure or eventual re-login never loses
 * the original idempotency key. Definite validation rejections release it.
 */
export function paymentFailureKeepsPendingIntent(error: unknown): boolean {
  if (paymentFailureIsAmbiguous(error)) return true;
  const status = errorStatus(error);
  return status === 401 || status === 403 || status === 409;
}

// Hold the lock through the response: queueing a second submit until after
// success would let it allocate a fresh key for the same click in another tab.
export async function withPaymentLock(
  scope: PaymentIntentScope,
  action: () => Promise<void>,
  report: (message: string) => void
): Promise<void> {
  if (!globalThis.navigator?.locks) {
    report("Payment locking is unavailable. Use a supported secure browser before recording payments.");
    return;
  }
  try {
    await navigator.locks.request(scopeStorageKey(scope), { ifAvailable: true }, async lock => {
      if (!lock) {
        report("A payment is already in progress for this trader. Check the ledger before trying again.");
        return;
      }
      await action();
    });
  } catch {
    report("Payment processing was interrupted. Check the ledger before trying again.");
  }
}
