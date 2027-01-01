import test from "node:test";
import assert from "node:assert/strict";
import {
  ENDPOINT_LEGACY_TRADER_PAYMENT,
  ENDPOINT_LEDGER_PAYMENT,
  discardPendingPaymentIntent,
  getPaymentIntentStorageStatus,
  listPendingPaymentIntents,
  paymentFailureIsAmbiguous,
  paymentFailureKeepsPendingIntent,
  paymentPayloadFingerprint,
  releasePaymentIntent,
  reservePaymentIntent,
  withPaymentLock,
} from "./payment_idempotency.ts";

class MemoryStorage {
  constructor(seed) {
    this.map = new Map(seed ?? []);
  }
  getItem(key) {
    return this.map.has(key) ? this.map.get(key) : null;
  }
  setItem(key, value) {
    this.map.set(key, String(value));
  }
  removeItem(key) {
    this.map.delete(key);
  }
}

function installStorage(storage) {
  Object.defineProperty(globalThis, "localStorage", {
    value: storage,
    configurable: true,
    writable: true,
  });
}

function scope(overrides = {}) {
  return {
    actorId: 42,
    endpoint: ENDPOINT_LEDGER_PAYMENT,
    traderId: 10,
    ...overrides,
  };
}

const fingerprintA = paymentPayloadFingerprint({
  trader_id: 10,
  amount: 100,
  payment_mode: "cash",
  screenshot_url: null,
});
const fingerprintB = paymentPayloadFingerprint({
  trader_id: 10,
  amount: 101,
  payment_mode: "cash",
  screenshot_url: null,
});

test("identical retry reuses key and survives restart via persistent storage", () => {
  const storage = new MemoryStorage();
  installStorage(storage);
  const s = scope();
  const first = reservePaymentIntent(s, fingerprintA);
  assert.equal(first.status, "reserved");
  assert.equal(first.reused, false);
  assert.match(first.idempotencyKey, /^[0-9a-f-]{36}$/i);

  const retry = reservePaymentIntent(s, fingerprintA);
  assert.deepEqual(retry, {
    status: "reserved",
    idempotencyKey: first.idempotencyKey,
    reused: true,
  });

  // Simulated app restart: fresh storage object with only persisted entries,
  // no module-level memory state.
  installStorage(new MemoryStorage([...storage.map.entries()]));
  const afterRestart = reservePaymentIntent(s, fingerprintA);
  assert.deepEqual(afterRestart, {
    status: "reserved",
    idempotencyKey: first.idempotencyKey,
    reused: true,
  });
});

test("changed details are blocked while a prior attempt is pending", () => {
  const storage = new MemoryStorage();
  installStorage(storage);
  const s = scope();
  const first = reservePaymentIntent(s, fingerprintA);
  assert.equal(first.status, "reserved");
  const before = storage.getItem([...storage.map.keys()][0]);

  const changed = reservePaymentIntent(s, fingerprintB);
  assert.equal(changed.status, "pending_resolution_required");
  assert.equal(changed.pending.length, 1);
  assert.equal(changed.pending[0].fingerprint, fingerprintA);
  assert.equal(storage.getItem([...storage.map.keys()][0]), before);
  assert.equal(listPendingPaymentIntents(s)[0].fingerprint, fingerprintA);

  const sameRetry = reservePaymentIntent(s, fingerprintA);
  assert.equal(sameRetry.status, "reserved");
  assert.equal(sameRetry.reused, true);
  assert.equal(sameRetry.idempotencyKey, first.idempotencyKey);
});

test("timeout followed by 401/403/409 retains pending key; definite 400 releases", () => {
  const storage = new MemoryStorage();
  installStorage(storage);
  const s = scope();
  const first = reservePaymentIntent(s, fingerprintA);
  assert.equal(first.status, "reserved");

  const timeout = new TypeError("network timeout");
  assert.equal(paymentFailureIsAmbiguous(timeout), true);
  assert.equal(paymentFailureKeepsPendingIntent(timeout), true);
  assert.equal(listPendingPaymentIntents(s).length, 1);

  for (const status of [401, 403, 409]) {
    const error = { status };
    assert.equal(paymentFailureIsAmbiguous(error), false);
    assert.equal(paymentFailureKeepsPendingIntent(error), true);
    const retry = reservePaymentIntent(s, fingerprintA);
    assert.equal(retry.status, "reserved");
    assert.equal(retry.idempotencyKey, first.idempotencyKey);
  }
  assert.equal(storage.map.size, 1);
  assert.equal(listPendingPaymentIntents(s).length, 1);

  const rejected = { status: 400 };
  assert.equal(paymentFailureKeepsPendingIntent(rejected), false);
  assert.equal(releasePaymentIntent(s, first.idempotencyKey), true);
  assert.equal(listPendingPaymentIntents(s).length, 0);
  const fresh = reservePaymentIntent(s, fingerprintA);
  assert.equal(fresh.status, "reserved");
  assert.notEqual(fresh.idempotencyKey, first.idempotencyKey);
});

test("success releases key and deliberate targeted discard allows a new payment", () => {
  const storage = new MemoryStorage();
  installStorage(storage);
  const s = scope({ endpoint: ENDPOINT_LEGACY_TRADER_PAYMENT });
  const first = reservePaymentIntent(s, fingerprintA);
  assert.equal(first.status, "reserved");

  assert.equal(discardPendingPaymentIntent(s, fingerprintA), true);
  assert.equal(listPendingPaymentIntents(s).length, 0);
  const second = reservePaymentIntent(s, fingerprintA);
  assert.equal(second.status, "reserved");
  assert.notEqual(second.idempotencyKey, first.idempotencyKey);

  assert.equal(releasePaymentIntent(s, second.idempotencyKey), true);
  const third = reservePaymentIntent(s, fingerprintA);
  assert.equal(third.status, "reserved");
  assert.notEqual(third.idempotencyKey, second.idempotencyKey);
});

test("targeted discard does not silently remove other pending attempts", () => {
  const storage = new MemoryStorage();
  installStorage(storage);
  const s = scope();
  const first = reservePaymentIntent(s, fingerprintA);
  assert.equal(first.status, "reserved");
  const [storageKey] = [...storage.map.keys()];
  const secondKey = "11111111-2222-4333-8444-555555555555";
  storage.setItem(
    storageKey,
    JSON.stringify({
      [fingerprintA]: {
        idempotency_key: first.idempotencyKey,
        created_at: "2027-01-01T00:00:00.000Z",
      },
      [fingerprintB]: {
        idempotency_key: secondKey,
        created_at: "2027-01-01T00:01:00.000Z",
      },
    })
  );
  assert.equal(listPendingPaymentIntents(s).length, 2);
  assert.equal(discardPendingPaymentIntent(s, fingerprintA), true);
  const remaining = listPendingPaymentIntents(s);
  assert.equal(remaining.length, 1);
  assert.equal(remaining[0].fingerprint, fingerprintB);
  const retryB = reservePaymentIntent(s, fingerprintB);
  assert.equal(retryB.status, "reserved");
  assert.equal(retryB.idempotencyKey, secondKey);
});

test("persistent storage failures fail closed with no volatile fallback key", () => {
  installStorage(undefined);
  assert.deepEqual(reservePaymentIntent(scope(), fingerprintA), {
    status: "storage_error",
    reason: "unavailable",
  });

  installStorage({
    getItem() {
      throw new Error("blocked");
    },
    setItem() {},
    removeItem() {},
  });
  assert.deepEqual(reservePaymentIntent(scope(), fingerprintA), {
    status: "storage_error",
    reason: "unavailable",
  });

  const throwingWrite = new MemoryStorage();
  throwingWrite.setItem = () => {
    throw new Error("quota");
  };
  installStorage(throwingWrite);
  assert.deepEqual(reservePaymentIntent(scope(), fingerprintA), {
    status: "storage_error",
    reason: "unavailable",
  });
  assert.equal(listPendingPaymentIntents(scope()).length, 0);

  const silentNoop = new MemoryStorage();
  silentNoop.setItem = () => {};
  installStorage(silentNoop);
  assert.deepEqual(reservePaymentIntent(scope(), fingerprintA), {
    status: "storage_error",
    reason: "unavailable",
  });

  const working = new MemoryStorage();
  installStorage(working);
  const first = reservePaymentIntent(scope(), fingerprintA);
  assert.equal(first.status, "reserved");
  const [storageKey] = [...working.map.keys()];
  working.setItem(storageKey, "{not-json");
  assert.equal(getPaymentIntentStorageStatus(scope()), "corrupt");
  assert.deepEqual(reservePaymentIntent(scope(), fingerprintA), {
    status: "storage_error",
    reason: "corrupt",
  });
  working.setItem(storageKey, JSON.stringify({ [fingerprintA]: { idempotency_key: "bad", created_at: "x" } }));
  assert.deepEqual(reservePaymentIntent(scope(), fingerprintA), {
    status: "storage_error",
    reason: "corrupt",
  });
});

test("scope requires an authenticated actor and isolates actor/endpoint/trader", () => {
  const storage = new MemoryStorage();
  installStorage(storage);
  for (const actorId of [null, undefined, 0, "", "0", "anonymous"]) {
    assert.deepEqual(reservePaymentIntent(scope({ actorId }), fingerprintA), {
      status: "missing_actor",
    });
  }
  const a = reservePaymentIntent(scope(), fingerprintA);
  const otherActor = reservePaymentIntent(scope({ actorId: 43 }), fingerprintA);
  const otherEndpoint = reservePaymentIntent(
    scope({ endpoint: ENDPOINT_LEGACY_TRADER_PAYMENT }),
    fingerprintA
  );
  const otherTrader = reservePaymentIntent(scope({ traderId: 11 }), fingerprintA);
  assert.equal(a.status, "reserved");
  assert.equal(otherActor.status, "reserved");
  assert.equal(otherEndpoint.status, "reserved");
  assert.equal(otherTrader.status, "reserved");
  assert.equal(
    new Set([a.idempotencyKey, otherActor.idempotencyKey, otherEndpoint.idempotencyKey, otherTrader.idempotencyKey]).size,
    4
  );
});

test("overlapping tabs cannot initiate a second payment or discard the first", async () => {
  installStorage(new MemoryStorage());
  const previous = Object.getOwnPropertyDescriptor(navigator, "locks");
  const held = new Set();
  Object.defineProperty(navigator, "locks", {configurable: true, value: {
    async request(name, options, run) {
      assert.equal(options.ifAvailable, true);
      if (held.has(name)) return run(null);
      held.add(name);
      try { return await run({name}); } finally { held.delete(name); }
    }
  }});
  try {
    const errors = [];
    let sends = 0;
    const submit = () => withPaymentLock(scope(), async () => {
      assert.equal(reservePaymentIntent(scope(), fingerprintA).status, "reserved");
      sends++;
      await Promise.resolve();
    }, message => errors.push(message));
    await Promise.all([submit(), submit()]);
    assert.equal(sends, 1);
    assert.match(errors[0], /already in progress/);
  } finally {
    if (previous) Object.defineProperty(navigator, "locks", previous);
    else delete navigator.locks;
  }
});
