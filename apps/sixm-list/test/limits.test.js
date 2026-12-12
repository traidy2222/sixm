// Portions ported from GotTwoApples (https://github.com/TideOPL/GotTwoApples), master/src, by TideOPL and contributors, GPL-3.0-or-later.
// Tests for abuse limits, trusted-proxy IP parsing, and Upstash Redis enforcement.

import { test } from "node:test";
import assert from "node:assert/strict";
import { generateKeyPairSync, sign } from "node:crypto";

import { POST } from "../api/heartbeat.js";
import { GET } from "../api/servers.js";
import {
  DEFAULT_LIST_BURST,
  DEFAULT_LIST_RATE_PER_MIN,
  DEFAULT_MAX_BODY_BYTES,
  DEFAULT_MAX_SERVERS,
  DEFAULT_MAX_SERVERS_PER_IP,
  canonicalizeIp,
  clientAddress,
  parseTrustedProxy,
  readLimits,
} from "../lib/limits.js";
import { KEEP_FOR, fromAddress } from "../lib/listing.js";
import {
  PUT_SERVER_LUA,
  TOKEN_BUCKET_LUA,
  createMemoryStore,
  createUpstashStore,
  setStore,
} from "../lib/store.js";

function server() {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const key = publicKey.export({ format: "der", type: "spki" }).subarray(12).toString("hex");
  return { key, privateKey };
}

const listing = {
  name: "Test Arena",
  description: "abuse limits test",
  tags: ["test"],
  port: 30120,
  players: ["p1"],
  max_players: 16,
  fingerprint: "cd".repeat(32),
  version: 6,
};

function beat(s, fields, time, headers = { "x-real-ip": "203.0.113.7" }) {
  const payload = JSON.stringify({ key: s.key, time, ...fields });
  const sig = sign(null, Buffer.from(payload), s.privateKey).toString("hex");
  return new Request("http://list/api/heartbeat", {
    method: "POST",
    headers,
    body: JSON.stringify({ payload, sig }),
  });
}

async function withEnv(vars, fn) {
  const prev = {};
  for (const [k, v] of Object.entries(vars)) {
    prev[k] = process.env[k];
    if (v === undefined) delete process.env[k];
    else process.env[k] = String(v);
  }
  try {
    return await fn();
  } finally {
    for (const [k, v] of Object.entries(prev)) {
      if (v === undefined) delete process.env[k];
      else process.env[k] = v;
    }
  }
}

/**
 * Minimal fake Upstash Redis REST `/pipeline` server driven by an explicit clock.
 * Implements the Redis commands and both atomic Lua scripts used by `lib/store.js`.
 */
function createFakeUpstash({ token = "test-token", now }) {
  // key -> { type: "string"|"set", value: string|Set<string>, until: number (ms, Infinity = no expiry) }
  const db = new Map();

  function live(key) {
    const rec = db.get(key);
    if (!rec) return null;
    if (rec.until <= now()) {
      db.delete(key);
      return null;
    }
    return rec;
  }

  function getSet(key) {
    const rec = live(key);
    if (!rec) return null;
    if (rec.type !== "set") throw new Error("WRONGTYPE");
    return rec.value;
  }

  function ensureSet(key) {
    let rec = live(key);
    if (!rec) {
      rec = { type: "set", value: new Set(), until: Infinity };
      db.set(key, rec);
    }
    if (rec.type !== "set") throw new Error("WRONGTYPE");
    return rec;
  }

  function execCmd(cmd) {
    const op = String(cmd[0]).toUpperCase();
    if (op === "GET") {
      const rec = live(cmd[1]);
      return rec && rec.type === "string" ? rec.value : null;
    }
    if (op === "MGET") {
      return cmd.slice(1).map((k) => {
        const rec = live(k);
        return rec && rec.type === "string" ? rec.value : null;
      });
    }
    if (op === "SET") {
      let until = Infinity;
      for (let i = 3; i < cmd.length; i += 2) {
        if (String(cmd[i]).toUpperCase() === "EX") until = now() + Number(cmd[i + 1]) * 1000;
      }
      db.set(cmd[1], { type: "string", value: String(cmd[2]), until });
      return "OK";
    }
    if (op === "DEL") {
      let n = 0;
      for (const k of cmd.slice(1)) if (db.delete(k)) n++;
      return n;
    }
    if (op === "EXISTS") {
      return live(cmd[1]) ? 1 : 0;
    }
    if (op === "EXPIRE") {
      const rec = live(cmd[1]);
      if (!rec) return 0;
      rec.until = now() + Number(cmd[2]) * 1000;
      return 1;
    }
    if (op === "SADD") {
      const rec = ensureSet(cmd[1]);
      let added = 0;
      for (const m of cmd.slice(2)) {
        if (!rec.value.has(m)) {
          rec.value.add(m);
          added++;
        }
      }
      return added;
    }
    if (op === "SREM") {
      const s = getSet(cmd[1]);
      if (!s) return 0;
      let removed = 0;
      for (const m of cmd.slice(2)) if (s.delete(m)) removed++;
      return removed;
    }
    if (op === "SMEMBERS") {
      const s = getSet(cmd[1]);
      return s ? [...s] : [];
    }
    if (op === "SCARD") {
      const s = getSet(cmd[1]);
      return s ? s.size : 0;
    }
    if (op === "SISMEMBER") {
      const s = getSet(cmd[1]);
      return s && s.has(cmd[2]) ? 1 : 0;
    }
    if (op === "EVAL") {
      const script = cmd[1];
      const numKeys = Number(cmd[2]);
      const keys = cmd.slice(3, 3 + numKeys);
      const argv = cmd.slice(3 + numKeys);
      for (const k of keys) assert.ok(k.length > 0, "EVAL KEYS entries must be non-empty");

      if (script === TOKEN_BUCKET_LUA) {
        const nowMs = Number(argv[0]);
        const cap = Number(argv[1]);
        const rate = Number(argv[2]);
        const ttl = Number(argv[3]);
        let tokens = cap;
        let lastMs = nowMs;
        const cur = execCmd(["GET", keys[0]]);
        if (cur) {
          const sep = cur.indexOf(":");
          if (sep !== -1) {
            const t = Number(cur.slice(0, sep));
            const ts = Number(cur.slice(sep + 1));
            if (Number.isFinite(t) && Number.isFinite(ts)) {
              tokens = t;
              lastMs = ts;
            }
          }
        }
        let elapsed = nowMs - lastMs;
        if (elapsed > 0) {
          const maxElapsed = Math.ceil(cap / rate);
          if (elapsed > maxElapsed) elapsed = maxElapsed;
          tokens = Math.min(cap, tokens + elapsed * rate);
          lastMs = nowMs;
        }
        if (tokens >= 1_000_000) {
          tokens -= 1_000_000;
          execCmd(["SET", keys[0], `${tokens}:${lastMs}`, "EX", String(ttl)]);
          return [1, 0];
        }
        execCmd(["SET", keys[0], `${tokens}:${lastMs}`, "EX", String(ttl)]);
        const deficit = 1_000_000 - tokens;
        const waitMs = Math.ceil(deficit / rate);
        return [0, Math.max(1, Math.ceil(waitMs / 1000))];
      }

      if (script === PUT_SERVER_LUA) {
        const [key, val, ttlStr, maxSrvStr, maxIpStr, prefix, ipIdxStr, oldIpIdxStr] = argv;
        const ttl = Number(ttlStr);
        const maxServers = Number(maxSrvStr);
        const maxPerIp = Number(maxIpStr);
        const ipIdx = Number(ipIdxStr);
        const oldIpIdx = Number(oldIpIdxStr);

        const existing = execCmd(["EXISTS", keys[0]]) === 1;
        const ipKey = ipIdx > 0 ? keys[ipIdx - 1] : null;
        const oldIpKey = oldIpIdx > 0 ? keys[oldIpIdx - 1] : null;

        const pruneAndCount = (setKey) => {
          const members = execCmd(["SMEMBERS", setKey]);
          let liveCount = 0;
          for (const m of members) {
            if (execCmd(["EXISTS", prefix + m]) === 1) liveCount++;
            else execCmd(["SREM", setKey, m]);
          }
          return liveCount;
        };

        const sameIp = existing && ipKey !== null && execCmd(["SISMEMBER", ipKey, key]) === 1;
        if (ipKey !== null && !sameIp) {
          let ipCount = execCmd(["SCARD", ipKey]);
          if (ipCount >= maxPerIp) ipCount = pruneAndCount(ipKey);
          if (ipCount >= maxPerIp) return [0, "ip"];
        }
        if (!existing) {
          let gCount = execCmd(["SCARD", keys[1]]);
          if (gCount >= maxServers) gCount = pruneAndCount(keys[1]);
          if (gCount >= maxServers) return [0, "global"];
        }
        execCmd(["SET", keys[0], val, "EX", String(ttl)]);
        execCmd(["SADD", keys[1], key]);
        if (oldIpKey !== null && oldIpKey !== ipKey) execCmd(["SREM", oldIpKey, key]);
        if (ipKey !== null) {
          execCmd(["SADD", ipKey, key]);
          execCmd(["EXPIRE", ipKey, String(ttl + 60)]);
        }
        return [1, "ok"];
      }

      throw new Error("unexpected EVAL script");
    }
    throw new Error(`unsupported Redis command: ${op}`);
  }

  async function fetchImpl(url, init) {
    assert.equal(url, "https://fake-upstash.test/pipeline");
    assert.equal(init.method, "POST");
    assert.equal(init.headers.Authorization, `Bearer ${token}`);
    const commands = JSON.parse(init.body);
    const out = commands.map((c) => {
      try {
        return { result: execCmd(c) };
      } catch (e) {
        return { error: String(e.message || e) };
      }
    });
    return new Response(JSON.stringify(out), { status: 200, headers: { "Content-Type": "application/json" } });
  }

  return { fetchImpl, db };
}

test("readLimits defaults and env overrides", () => {
  const def = readLimits({});
  assert.equal(def.maxServers, DEFAULT_MAX_SERVERS);
  assert.equal(def.maxServersPerIp, DEFAULT_MAX_SERVERS_PER_IP);
  assert.equal(def.maxBodyBytes, DEFAULT_MAX_BODY_BYTES);
  assert.equal(def.listRatePerMin, DEFAULT_LIST_RATE_PER_MIN);
  assert.equal(def.listBurst, DEFAULT_LIST_BURST);
  assert.equal(def.heartbeatBurst, 25);
  assert.equal(def.heartbeatRatePerMin, 120);
  assert.equal(def.beatMinInterval, 10);
  assert.equal(def.trustedProxy.kind, "none");

  const custom = readLimits({
    MAX_SERVERS: "500",
    MAX_SERVERS_PER_IP: "40",
    MAX_BODY_BYTES: "8192",
    HEARTBEAT_MIN_INTERVAL_SECS: "0",
    LIST_RATE_PER_MIN: "30",
    LIST_BURST: "5",
    TRUSTED_PROXY: "loopback",
  });
  assert.equal(custom.maxServers, 500);
  assert.equal(custom.maxServersPerIp, 40);
  assert.equal(custom.maxBodyBytes, 8192);
  assert.equal(custom.beatMinInterval, 0);
  assert.equal(custom.heartbeatBurst, 45);
  assert.equal(custom.heartbeatRatePerMin, 180);
  assert.equal(custom.listRatePerMin, 30);
  assert.equal(custom.listBurst, 5);
  assert.equal(custom.trustedProxy.kind, "loopback");

  const invalid = readLimits({ MAX_SERVERS: "0", MAX_BODY_BYTES: "nope", LIST_BURST: "-5" });
  assert.equal(invalid.maxServers, DEFAULT_MAX_SERVERS);
  assert.equal(invalid.maxBodyBytes, DEFAULT_MAX_BODY_BYTES);
  assert.equal(invalid.listBurst, DEFAULT_LIST_BURST);
});

test("client IP prefers Vercel headers and rightmost untrusted X-Forwarded-For, never leftmost", () => {
  const req = (headers) => new Request("http://list/api/heartbeat", { headers });

  // Vercel header beats spoofed X-Forwarded-For and X-Real-IP.
  assert.equal(
    clientAddress(req({ "x-vercel-forwarded-for": "203.0.113.10", "x-real-ip": "198.51.100.2", "x-forwarded-for": "192.0.2.1, 198.51.100.3" })),
    "203.0.113.10",
  );
  // x-real-ip beats spoofed X-Forwarded-For.
  assert.equal(
    clientAddress(req({ "x-real-ip": "203.0.113.11", "x-forwarded-for": "192.0.2.1, 198.51.100.3" })),
    "203.0.113.11",
  );
  // X-Forwarded-For alone takes rightmost hop, never leftmost.
  assert.equal(
    clientAddress(req({ "x-forwarded-for": "192.0.2.1, 203.0.113.12" })),
    "203.0.113.12",
  );
  // Canonicalizes IPv4-mapped IPv6 and uppercase/expanded IPv6.
  assert.equal(canonicalizeIp("::ffff:203.0.113.7"), "203.0.113.7");
  assert.equal(canonicalizeIp("::ffff:cb00:7107"), "203.0.113.7");
  assert.equal(canonicalizeIp("2001:0DB8:0000:0000::1"), "2001:db8::1");
  assert.equal(clientAddress(req({ "x-forwarded-for": "::ffff:203.0.113.13" })), "203.0.113.13");

  // Trusted proxy allowlist (IPv4, CIDR, IPv6 CIDR): walks right-to-left skipping trusted proxies.
  const proxy = parseTrustedProxy("127.0.0.1, 172.16.0.0/12, 2001:db8:ff::/48");
  assert.equal(
    clientAddress(req({ "x-vercel-forwarded-for": "172.20.5.9", "x-forwarded-for": "192.0.2.99, 203.0.113.55, 127.0.0.1" }), proxy),
    "203.0.113.55",
  );
  // Direct untrusted edge IP ignores spoofed XFF.
  assert.equal(
    clientAddress(req({ "x-vercel-forwarded-for": "198.51.100.5", "x-forwarded-for": "192.0.2.99" }), proxy),
    "198.51.100.5",
  );
  // Invalid hop fails closed (does not trust spoofed leftmost hop).
  assert.equal(
    clientAddress(req({ "x-vercel-forwarded-for": "127.0.0.1", "x-forwarded-for": "192.0.2.99, garbage, 127.0.0.1" }), proxy),
    "127.0.0.1",
  );
  // IPv6 trusted proxy CIDR skipped right-to-left.
  assert.equal(
    clientAddress(req({ "x-forwarded-for": "192.0.2.1, 2001:db8:1::9, 2001:db8:ff::1" }), proxy),
    "2001:db8:1::9",
  );
  // Loopback policy skips 127.0.0.0/8 and ::1.
  const loopback = parseTrustedProxy("loopback");
  assert.equal(
    clientAddress(req({ "x-forwarded-for": "192.0.2.1, 203.0.113.44, ::1, 127.0.0.5" }), loopback),
    "203.0.113.44",
  );
  // `any` policy uses rightmost XFF hop, never leftmost.
  assert.equal(
    clientAddress(req({ "x-forwarded-for": "192.0.2.1, 203.0.113.88" }), parseTrustedProxy("any")),
    "203.0.113.88",
  );
  // fromAddress delegates to the same logic.
  assert.equal(fromAddress(req({ "x-forwarded-for": "192.0.2.1, 203.0.113.9" })), "203.0.113.9");
});

test("body limit rejects oversized bodies by UTF-8 byte length", async () => {
  const s = server();
  const nowMs = 1_750_000_000_000;
  setStore(createMemoryStore({ now: () => nowMs }));
  try {
    // A body of exactly the limit passes the size check (fails JSON parse with 400, not 413).
    const exact = new Request("http://list/api/heartbeat", {
      method: "POST",
      headers: { "x-real-ip": "203.0.113.20" },
      body: "a".repeat(DEFAULT_MAX_BODY_BYTES),
    });
    assert.equal((await POST(exact)).status, 400);

    // One byte over the limit is rejected with 413.
    const big = new Request("http://list/api/heartbeat", {
      method: "POST",
      headers: { "x-real-ip": "203.0.113.20" },
      body: "a".repeat(DEFAULT_MAX_BODY_BYTES + 1),
    });
    assert.equal((await POST(big)).status, 413);

    // Multi-byte UTF-8 counts bytes, not characters: 3-byte chars past the limit, though .length is a third of it.
    const utf8Big = new Request("http://list/api/heartbeat", {
      method: "POST",
      headers: { "x-real-ip": "203.0.113.20" },
      body: "\u2603".repeat(Math.ceil((DEFAULT_MAX_BODY_BYTES + 1) / 3)),
    });
    assert.equal((await POST(utf8Big)).status, 413);

    // Oversized Content-Length is rejected immediately with 413.
    const clBig = new Request("http://list/api/heartbeat", {
      method: "POST",
      headers: { "x-real-ip": "203.0.113.20", "content-length": String(DEFAULT_MAX_BODY_BYTES + 10) },
      body: "{}",
    });
    assert.equal((await POST(clBig)).status, 413);

    // Env override MAX_BODY_BYTES lowers the cutoff.
    await withEnv({ MAX_BODY_BYTES: "200" }, async () => {
      const r = await POST(beat(s, listing, Math.floor(nowMs / 1000)));
      assert.equal(r.status, 413);
    });
  } finally {
    setStore(null);
  }
});

// Run the full abuse-limit matrix against both the in-memory store and fake Upstash Redis.
for (const backend of ["memory", "upstash"]) {
  test(`[${backend}] per-IP token bucket limits heartbeats and GET /api/servers and refills over time`, async () => {
    let nowMs = 1_750_000_000_000;
    const now = () => nowMs;
    let fake = null;
    if (backend === "memory") {
      setStore(createMemoryStore({ now }));
    } else {
      fake = createFakeUpstash({ now });
      setStore(createUpstashStore({ url: "https://fake-upstash.test", token: "test-token", fetchImpl: fake.fetchImpl, now }));
    }

    try {
      await withEnv({
        HEARTBEAT_RATE_PER_MIN: "60", // 1 token / sec
        HEARTBEAT_BURST: "3",
        LIST_RATE_PER_MIN: "60", // 1 token / sec
        LIST_BURST: "2",
      }, async () => {
        const t = Math.floor(nowMs / 1000);
        // 3 distinct keys from the same IP consume the burst of 3.
        for (let i = 0; i < 3; i++) {
          const r = await POST(beat(server(), listing, t, { "x-real-ip": "203.0.113.30" }));
          assert.equal(r.status, 200);
        }
        // 4th request from the same IP is rate limited with Retry-After.
        const limited = await POST(beat(server(), listing, t, { "x-real-ip": "203.0.113.30" }));
        assert.equal(limited.status, 429);
        assert.ok(Number(limited.headers.get("retry-after")) >= 1);
        assert.equal(limited.headers.get("cache-control"), "no-store");

        // Another IP has its own bucket.
        const other = await POST(beat(server(), listing, t, { "x-real-ip": "203.0.113.31" }));
        assert.equal(other.status, 200);

        // Advance 1 s -> 1 token refills.
        nowMs += 1000;
        const refilled = await POST(beat(server(), listing, Math.floor(nowMs / 1000), { "x-real-ip": "203.0.113.30" }));
        assert.equal(refilled.status, 200);

        // GET /api/servers per-IP rate limit (burst 2).
        const g1 = await GET(new Request("http://list/api/servers", { headers: { "x-real-ip": "198.51.100.10" } }));
        assert.equal(g1.status, 200);
        const body1 = await g1.json();
        assert.equal(body1.store, backend);
        assert.equal((await GET(new Request("http://list/api/servers", { headers: { "x-real-ip": "198.51.100.10" } }))).status, 200);

        const g3 = await GET(new Request("http://list/api/servers", { headers: { "x-real-ip": "198.51.100.10" } }));
        assert.equal(g3.status, 429);
        assert.ok(Number(g3.headers.get("retry-after")) >= 1);
        assert.equal(g3.headers.get("cache-control"), "no-store");
        assert.equal(g3.headers.get("access-control-allow-origin"), "*");

        // Different IP is unaffected; advancing 1 s refills original IP.
        assert.equal((await GET(new Request("http://list/api/servers", { headers: { "x-real-ip": "198.51.100.11" } }))).status, 200);
        nowMs += 1000;
        assert.equal((await GET(new Request("http://list/api/servers", { headers: { "x-real-ip": "198.51.100.10" } }))).status, 200);
      });
    } finally {
      setStore(null);
    }
  });

  test(`[${backend}] per-IP active server cap, refresh, gone, expiry, migration, and owner IP privacy`, async () => {
    let nowMs = 1_750_000_000_000;
    const now = () => nowMs;
    if (backend === "memory") {
      setStore(createMemoryStore({ now }));
    } else {
      const fake = createFakeUpstash({ now });
      setStore(createUpstashStore({ url: "https://fake-upstash.test", token: "test-token", fetchImpl: fake.fetchImpl, now }));
    }

    try {
      await withEnv({
        MAX_SERVERS_PER_IP: "2",
        MAX_SERVERS: "10",
        HEARTBEAT_BURST: "50",
        HEARTBEAT_RATE_PER_MIN: "600",
      }, async () => {
        const s1 = server();
        const s2 = server();
        const s3 = server();
        const s4 = server();
        const t = () => Math.floor(nowMs / 1000);

        // Two fresh keys from IP A succeed (using --public address to verify owner IP is not leaked).
        assert.equal((await POST(beat(s1, { ...listing, address: "tunnel1.example.net" }, t(), { "x-real-ip": "203.0.113.40" }))).status, 200);
        assert.equal((await POST(beat(s2, listing, t(), { "x-real-ip": "203.0.113.40" }))).status, 200);

        // 3rd fresh key from IP A is rejected with 429.
        assert.equal((await POST(beat(s3, listing, t(), { "x-real-ip": "203.0.113.40" }))).status, 429);

        // Verify GET /api/servers never leaks private `owner` field.
        const listed = (await (await GET()).json()).servers;
        assert.equal(listed.length, 2);
        for (const srv of listed) {
          assert.equal("owner" in srv, false, "owner IP must not be exposed publicly");
          assert.equal("time" in srv, false);
        }
        assert.equal(listed.find((x) => x.key === s1.key).join, "tunnel1.example.net:30120");

        // Another IP (IP B) can still register.
        assert.equal((await POST(beat(s4, listing, t(), { "x-real-ip": "203.0.113.41" }))).status, 200);

        // Existing server s1 can still refresh from IP A even while IP A is at its cap.
        nowMs += 11_000;
        assert.equal((await POST(beat(s1, { ...listing, address: "tunnel1.example.net" }, t(), { "x-real-ip": "203.0.113.40" }))).status, 200);

        // Moving s4 from IP B to full IP A is refused with 429.
        assert.equal((await POST(beat(s4, listing, t(), { "x-real-ip": "203.0.113.40" }))).status, 429);

        // Moving s2 from IP A to IP B (1/2) succeeds and frees a slot on IP A.
        assert.equal((await POST(beat(s2, listing, t(), { "x-real-ip": "203.0.113.41" }))).status, 200);
        // IP B is now full (s4 + s2).
        assert.equal((await POST(beat(server(), listing, t(), { "x-real-ip": "203.0.113.41" }))).status, 429);
        // IP A now has room for s3.
        assert.equal((await POST(beat(s3, listing, t(), { "x-real-ip": "203.0.113.40" }))).status, 200);

        // Removing s3 via `gone: true` frees a slot on IP A.
        assert.equal((await POST(beat(s3, { gone: true }, t() + 1, { "x-real-ip": "203.0.113.40" }))).status, 200);
        assert.equal((await POST(beat(server(), listing, t() + 1, { "x-real-ip": "203.0.113.40" }))).status, 200);

        // Expiring all servers frees IP A's slots (prunes stale entries in Redis).
        nowMs += (KEEP_FOR + 5) * 1000;
        assert.equal((await POST(beat(server(), listing, t(), { "x-real-ip": "203.0.113.40" }))).status, 200);
      });
    } finally {
      setStore(null);
    }
  });

  test(`[${backend}] global active server cap returns 503, allows refreshes, and frees slots on gone/expiry`, async () => {
    let nowMs = 1_750_000_000_000;
    const now = () => nowMs;
    if (backend === "memory") {
      setStore(createMemoryStore({ now }));
    } else {
      const fake = createFakeUpstash({ now });
      setStore(createUpstashStore({ url: "https://fake-upstash.test", token: "test-token", fetchImpl: fake.fetchImpl, now }));
    }

    try {
      await withEnv({
        MAX_SERVERS: "3",
        MAX_SERVERS_PER_IP: "10",
        HEARTBEAT_BURST: "50",
        HEARTBEAT_RATE_PER_MIN: "600",
      }, async () => {
        const t = () => Math.floor(nowMs / 1000);
        const s1 = server();
        const s2 = server();
        const s3 = server();
        const s4 = server();

        assert.equal((await POST(beat(s1, listing, t(), { "x-real-ip": "203.0.113.51" }))).status, 200);
        assert.equal((await POST(beat(s2, listing, t(), { "x-real-ip": "203.0.113.52" }))).status, 200);
        assert.equal((await POST(beat(s3, listing, t(), { "x-real-ip": "203.0.113.53" }))).status, 200);

        // 4th server from a new IP hits the global cap -> 503.
        assert.equal((await POST(beat(s4, listing, t(), { "x-real-ip": "203.0.113.54" }))).status, 503);

        // Existing server s1 can still refresh while globally full.
        nowMs += 11_000;
        assert.equal((await POST(beat(s1, listing, t(), { "x-real-ip": "203.0.113.51" }))).status, 200);

        // `gone: true` frees a global slot -> s4 succeeds.
        assert.equal((await POST(beat(s2, { gone: true }, t(), { "x-real-ip": "203.0.113.52" }))).status, 200);
        assert.equal((await POST(beat(s4, listing, t(), { "x-real-ip": "203.0.113.54" }))).status, 200);
        assert.equal((await POST(beat(server(), listing, t(), { "x-real-ip": "203.0.113.55" }))).status, 503);

        // Let s3 expire (s3 was last refreshed at t0; s1 and s4 were refreshed at t0 + 11s).
        nowMs += (KEEP_FOR - 5) * 1000;
        assert.equal((await POST(beat(server(), listing, t(), { "x-real-ip": "203.0.113.55" }))).status, 200);

        // `all()` cleans up any expired entries cleanly.
        nowMs += (KEEP_FOR + 10) * 1000;
        const listed = (await (await GET()).json()).servers;
        assert.equal(listed.length, 0);
      });
    } finally {
      setStore(null);
    }
  });
}
