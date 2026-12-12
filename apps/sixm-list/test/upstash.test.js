// Portions ported from GotTwoApples (https://github.com/TideOPL/GotTwoApples), master/src, by TideOPL and contributors, GPL-3.0-or-later.
// Opt-in integration tests running the real Lua scripts against a Redis REST endpoint.
// Set UPSTASH_REDIS_REST_URL and UPSTASH_REDIS_REST_TOKEN to run; skipped otherwise.
// Uses a unique per-run key prefix and cleans up all test keys in finally.

import { test } from "node:test";
import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";

import { PRUNE_KEYS_LUA, createUpstashStore } from "../lib/store.js";

const REDIS_URL = (process.env.UPSTASH_REDIS_REST_URL || "").trim().replace(/\/+$/, "");
const REDIS_TOKEN = (process.env.UPSTASH_REDIS_REST_TOKEN || "").trim();
const SKIP_REASON =
  REDIS_URL && REDIS_TOKEN
    ? false
    : "set UPSTASH_REDIS_REST_URL and UPSTASH_REDIS_REST_TOKEN to run real Redis Lua integration tests";

async function pipeline(commands) {
  const r = await fetch(`${REDIS_URL}/pipeline`, {
    method: "POST",
    headers: { Authorization: `Bearer ${REDIS_TOKEN}`, "Content-Type": "application/json" },
    body: JSON.stringify(commands),
  });
  assert.equal(r.ok, true, `Redis REST returned HTTP ${r.status}`);
  const out = await r.json();
  for (const item of out) {
    assert.equal(item.error, undefined, `Redis command failed: ${item.error}`);
  }
  return out.map((item) => item.result);
}

function makeKey(label) {
  return `${label}_${randomBytes(8).toString("hex")}`;
}

function makeEntry(key, time, seen = time) {
  return {
    name: `Integration ${key.slice(0, 8)}`,
    description: "integration test",
    tags: ["test"],
    address: null,
    port: 30120,
    players: [],
    max_players: 16,
    fingerprint: "ab".repeat(32),
    version: 6,
    join: "203.0.113.1:30120",
    key,
    time,
    seen,
    since: time,
  };
}

function sleep(ms) {
  return new Promise((ok) => setTimeout(ok, ms));
}

test("real Upstash Redis executes Lua scripts for caps, rate limits, expiry, owner moves, and removal", { skip: SKIP_REASON }, async () => {
  const prefix = `sixm:test:${randomBytes(6).toString("hex")}:`;
  const store = createUpstashStore({ url: REDIS_URL, token: REDIS_TOKEN, prefix });

  const trackedKeys = new Set();
  const trackedIps = new Set();
  const trackedBuckets = new Set();

  const trackKey = (k) => {
    trackedKeys.add(k);
    return k;
  };
  const trackIp = (ip) => {
    trackedIps.add(ip);
    return ip;
  };
  const trackBucket = (bucket, ip) => {
    trackedBuckets.add(`${prefix}rl:${bucket}:${ip}`);
  };

  try {
    const baseTime = Math.floor(Date.now() / 1000);

    // 1. TOKEN_BUCKET_LUA: burst allowance, rejection with Retry-After, per-IP isolation.
    const rlIpA = trackIp("203.0.113.201");
    const rlIpB = trackIp("203.0.113.202");
    trackBucket("hb", rlIpA);
    trackBucket("hb", rlIpB);
    assert.deepEqual(await store.takeToken("hb", rlIpA, 60, 2), { ok: true });
    assert.deepEqual(await store.takeToken("hb", rlIpA, 60, 2), { ok: true });
    const limited = await store.takeToken("hb", rlIpA, 60, 2);
    assert.equal(limited.ok, false);
    assert.ok(limited.retryAfter >= 1);
    assert.deepEqual(await store.takeToken("hb", rlIpB, 60, 2), { ok: true });

    // 2. Per-IP cap admission, replay/interval checks, owner move, concurrent moves, and atomic removal.
    const ipA = trackIp("203.0.113.210");
    const ipB = trackIp("203.0.113.211");
    const ipC = trackIp("203.0.113.212");
    const ipD = trackIp("203.0.113.213");
    const k1 = trackKey(makeKey("k1"));
    const k2 = trackKey(makeKey("k2"));
    const k3 = trackKey(makeKey("k3"));
    const k4 = trackKey(makeKey("k4"));

    assert.deepEqual(
      await store.put(k1, makeEntry(k1, baseTime), 60, {
        ownerIp: ipA,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime,
        nowSec: baseTime,
        minInterval: 10,
      }),
      { ok: true },
    );
    assert.deepEqual(
      await store.put(k2, makeEntry(k2, baseTime), 60, {
        ownerIp: ipA,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime,
        nowSec: baseTime,
        minInterval: 10,
      }),
      { ok: true },
    );

    // Per-IP cap (2) blocks a 3rd key on IP A.
    assert.deepEqual(
      await store.put(k3, makeEntry(k3, baseTime), 60, {
        ownerIp: ipA,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime,
        nowSec: baseTime,
        minInterval: 10,
      }),
      { ok: false, reason: "ip" },
    );

    // Replay and min-interval checks run atomically inside PUT_SERVER_LUA.
    assert.deepEqual(
      await store.put(k1, makeEntry(k1, baseTime), 60, {
        ownerIp: ipA,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime,
        nowSec: baseTime + 15,
        minInterval: 10,
      }),
      { ok: false, reason: "old" },
    );
    const tooFast = await store.put(k1, makeEntry(k1, baseTime + 1), 60, {
      ownerIp: ipA,
      maxServers: 10,
      maxServersPerIp: 2,
      beatTime: baseTime + 1,
      nowSec: baseTime + 2,
      minInterval: 10,
    });
    assert.equal(tooFast.ok, false);
    assert.equal(tooFast.reason, "interval");
    assert.ok(tooFast.retryAfter >= 1);

    // Existing key refreshes while IP A is at its cap.
    assert.deepEqual(
      await store.put(k1, makeEntry(k1, baseTime + 11, baseTime + 11), 60, {
        ownerIp: ipA,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime + 11,
        nowSec: baseTime + 11,
        minInterval: 10,
      }),
      { ok: true },
    );

    // Admit k4 on IP B; moving k4 to full IP A fails; moving k2 from IP A to IP B succeeds and frees IP A.
    assert.deepEqual(
      await store.put(k4, makeEntry(k4, baseTime), 60, {
        ownerIp: ipB,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime,
        nowSec: baseTime,
        minInterval: 0,
      }),
      { ok: true },
    );
    assert.deepEqual(
      await store.put(k4, makeEntry(k4, baseTime + 1), 60, {
        ownerIp: ipA,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime + 1,
        nowSec: baseTime + 1,
        minInterval: 0,
      }),
      { ok: false, reason: "ip" },
    );
    assert.deepEqual(
      await store.put(k2, makeEntry(k2, baseTime + 1), 60, {
        ownerIp: ipB,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime + 1,
        nowSec: baseTime + 1,
        minInterval: 0,
      }),
      { ok: true },
    );

    // Verify owner key and IP sets directly in Redis after move.
    const [ownerOfK2, k2InA, k2InB] = await pipeline([
      ["GET", `${prefix}owner:${k2}`],
      ["SISMEMBER", `${prefix}ip:${ipA}`, k2],
      ["SISMEMBER", `${prefix}ip:${ipB}`, k2],
    ]);
    assert.equal(ownerOfK2, ipB);
    assert.equal(k2InA, 0);
    assert.equal(k2InB, 1);

    // IP A now has a free slot for k3.
    assert.deepEqual(
      await store.put(k3, makeEntry(k3, baseTime + 2), 60, {
        ownerIp: ipA,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime + 2,
        nowSec: baseTime + 2,
        minInterval: 0,
      }),
      { ok: true },
    );

    // Concurrent owner moves on k3 (to IP C and IP D): k3 must end in strictly one IP set.
    const [mvC, mvD] = await Promise.all([
      store.put(k3, makeEntry(k3, baseTime + 3), 60, {
        ownerIp: ipC,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime + 3,
        nowSec: baseTime + 3,
        minInterval: 0,
      }),
      store.put(k3, makeEntry(k3, baseTime + 4), 60, {
        ownerIp: ipD,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime + 4,
        nowSec: baseTime + 4,
        minInterval: 0,
      }),
    ]);
    assert.equal(mvD.ok, true, "newer concurrent move must succeed");
    assert.ok(mvC.ok || mvC.reason === "old");
    const [ownerOfK3, k3InA, k3InC, k3InD] = await pipeline([
      ["GET", `${prefix}owner:${k3}`],
      ["SISMEMBER", `${prefix}ip:${ipA}`, k3],
      ["SISMEMBER", `${prefix}ip:${ipC}`, k3],
      ["SISMEMBER", `${prefix}ip:${ipD}`, k3],
    ]);
    assert.equal(ownerOfK3, ipD);
    assert.equal(k3InA, 0);
    assert.equal(k3InC, 0);
    assert.equal(k3InD, 1);

    // Atomic removal: stale beatTime is refused; valid remove frees current owner IP set without passing ownerIp.
    assert.deepEqual(await store.remove(k3, { beatTime: baseTime + 3 }), { ok: false, reason: "old" });
    assert.ok(await store.get(k3));
    assert.deepEqual(await store.remove(k3, { beatTime: baseTime + 5 }), { ok: true });
    assert.equal(await store.get(k3), null);
    const [k3OwnerAfter, k3InDAfter] = await pipeline([
      ["GET", `${prefix}owner:${k3}`],
      ["SISMEMBER", `${prefix}ip:${ipD}`, k3],
    ]);
    assert.equal(k3OwnerAfter, null);
    assert.equal(k3InDAfter, 0);

    // Concurrent move + removal: whichever order executes in Redis, no duplicate IP-set membership remains.
    const k5 = trackKey(makeKey("k5"));
    assert.deepEqual(
      await store.put(k5, makeEntry(k5, baseTime), 60, {
        ownerIp: ipC,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime,
        nowSec: baseTime,
        minInterval: 0,
      }),
      { ok: true },
    );
    await Promise.all([
      store.put(k5, makeEntry(k5, baseTime + 1), 60, {
        ownerIp: ipD,
        maxServers: 10,
        maxServersPerIp: 2,
        beatTime: baseTime + 1,
        nowSec: baseTime + 1,
        minInterval: 0,
      }),
      store.remove(k5, { beatTime: baseTime + 2 }),
    ]);
    const [k5Srv, k5Owner, k5InC, k5InD] = await pipeline([
      ["GET", `${prefix}srv:${k5}`],
      ["GET", `${prefix}owner:${k5}`],
      ["SISMEMBER", `${prefix}ip:${ipC}`, k5],
      ["SISMEMBER", `${prefix}ip:${ipD}`, k5],
    ]);
    assert.equal(k5InC, 0);
    if (k5Srv === null) {
      assert.equal(k5Owner, null);
      assert.equal(k5InD, 0);
    } else {
      assert.equal(k5Owner, ipD);
      assert.equal(k5InD, 1);
      await store.remove(k5);
    }

    // Clean up remaining keys from section 2 before global-cap check.
    await store.remove(k1);
    await store.remove(k2);
    await store.remove(k4);

    // 3. Global cap admission (maxServers = 2) and refresh at cap.
    const g1 = trackKey(makeKey("g1"));
    const g2 = trackKey(makeKey("g2"));
    const g3 = trackKey(makeKey("g3"));
    assert.deepEqual(await store.put(g1, makeEntry(g1, baseTime), 60, { ownerIp: ipA, maxServers: 2, maxServersPerIp: 5 }), { ok: true });
    assert.deepEqual(await store.put(g2, makeEntry(g2, baseTime), 60, { ownerIp: ipB, maxServers: 2, maxServersPerIp: 5 }), { ok: true });
    assert.deepEqual(await store.put(g3, makeEntry(g3, baseTime), 60, { ownerIp: ipC, maxServers: 2, maxServersPerIp: 5 }), { ok: false, reason: "global" });
    // Existing server g1 refreshes while globally full.
    assert.deepEqual(await store.put(g1, makeEntry(g1, baseTime + 1), 60, { ownerIp: ipA, maxServers: 2, maxServersPerIp: 5 }), { ok: true });
    // Removing g2 frees a global slot -> g3 succeeds.
    assert.deepEqual(await store.remove(g2), { ok: true });
    assert.deepEqual(await store.put(g3, makeEntry(g3, baseTime + 1), 60, { ownerIp: ipC, maxServers: 2, maxServersPerIp: 5 }), { ok: true });
    await store.remove(g1);
    await store.remove(g3);

    // 4. TTL expiry, lazy pruning in PUT_SERVER_LUA, and EXISTS-checked PRUNE_KEYS_LUA in all().
    const e1 = trackKey(makeKey("exp1"));
    const e2 = trackKey(makeKey("exp2"));
    const liveKey = trackKey(makeKey("live"));
    assert.deepEqual(await store.put(e1, makeEntry(e1, baseTime), 1, { ownerIp: ipA, maxServers: 1, maxServersPerIp: 1 }), { ok: true });
    // Immediately blocked by per-IP and global caps.
    assert.deepEqual(await store.put(e2, makeEntry(e2, baseTime), 30, { ownerIp: ipA, maxServers: 1, maxServersPerIp: 1 }), { ok: false, reason: "ip" });
    assert.deepEqual(await store.put(e2, makeEntry(e2, baseTime), 30, { ownerIp: ipB, maxServers: 1, maxServersPerIp: 1 }), { ok: false, reason: "global" });

    // Wait past the 1 s Redis TTL; PUT_SERVER_LUA must prune expired e1 from ipA and keysSet.
    await sleep(1400);
    assert.deepEqual(await store.put(e2, makeEntry(e2, baseTime + 2), 1, { ownerIp: ipA, maxServers: 2, maxServersPerIp: 1 }), { ok: true });
    assert.deepEqual(await store.put(liveKey, makeEntry(liveKey, baseTime + 2), 30, { ownerIp: ipB, maxServers: 2, maxServersPerIp: 1 }), { ok: true });

    // Wait past e2's 1 s TTL; PRUNE_KEYS_LUA must drop expired e2 but never drop liveKey even if passed both.
    await sleep(1400);
    const [pruned] = await pipeline([["EVAL", PRUNE_KEYS_LUA, "1", `${prefix}keys`, `${prefix}srv:`, liveKey, e2]]);
    assert.equal(pruned, 1);
    const listed = await store.all();
    assert.deepEqual(listed.map((s) => s.key), [liveKey]);
  } finally {
    const delKeys = [
      `${prefix}keys`,
      `${prefix}keys:exp`,
      ...[...trackedKeys].flatMap((k) => [`${prefix}srv:${k}`, `${prefix}owner:${k}`]),
      ...[...trackedIps].map((ip) => `${prefix}ip:${ip}`),
      ...trackedBuckets,
    ];
    if (delKeys.length) {
      await pipeline([["DEL", ...delKeys]]).catch(() => {});
    }
  }
});
