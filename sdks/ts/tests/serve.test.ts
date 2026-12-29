import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { createInterface } from "node:readline";
import { type TestContext, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";

import { type Deliver, LeaseEnded, StatementFailed, Switchboard, serve } from "../src/index.js";

const SERVER = fileURLToPath(new URL("../../../../target/debug/serve", import.meta.url));

/** A connection to a server on a fresh log. `cargo xtask sdks` builds it. */
async function connect(t: TestContext, database: string): Promise<Switchboard> {
  const server = spawn(SERVER, [`swb_ts_${database}`], { stdio: ["pipe", "pipe", "inherit"] });
  t.after(() => server.stdin.end());
  const [url] = (await once(createInterface(server.stdout), "line")) as [string];
  const layer = new Switchboard(url);
  await layer.runStatement(
    `CREATE EVENT job.queued VERSION 1 (k TEXT, n INT);
     CREATE TARGET TYPE shell VERSION 1
       TARGET OPTIONS (path TEXT NOT NULL) SUBSCRIPTION OPTIONS (command TEXT);
     CREATE TARGET box TYPE shell OPTIONS (path = '/a');
     CREATE TARGET other TYPE shell OPTIONS (path = '/b');`,
  );
  return layer;
}

const subscribe = (name: string, target = "box", clauses = "") =>
  `CREATE SUBSCRIPTION ${name} AS SELECT k, n FROM job.queued PARTITION BY k
   MAX ATTEMPTS 2 DELIVER TO ${target} ${clauses}`;

const queue = (layer: Switchboard, k: string, n: number) =>
  layer.runStatement(`INSERT INTO job.queued (k, n) VALUES ('${k}', ${n})`);

const key = async (layer: Switchboard, k = "a") =>
  (await layer.select(`SELECT * FROM system.keys WHERE key = '${k}'`))[0];

async function until<T>(check: () => T | Promise<T>): Promise<NonNullable<T>> {
  for (const end = Date.now() + 20_000; Date.now() < end; await sleep(50)) {
    const value = await check();
    if (value) return value;
  }
  throw new Error("timed out");
}

/** Serves while `body` runs, and returns once everything's been given back. */
async function serving(
  layer: Switchboard,
  deliver: Deliver,
  options: { lease?: number; targets?: string[] },
  body: () => Promise<void>,
): Promise<void> {
  const stop = new AbortController();
  const running = serve(layer, deliver, { type: "shell", signal: stop.signal, ...options });
  try {
    await body();
  } finally {
    stop.abort();
    await running;
  }
}

test("it follows the catalog", async (t) => {
  const layer = await connect(t, "catalog");
  const delivered: unknown[] = [];
  const deliver: Deliver = async ({ name, options, target }, { events }) => {
    delivered.push([name, options.command, target.options.path, events[0]?.n]);
  };
  const next = () => until(() => delivered.shift());
  await serving(layer, deliver, { targets: ["box"] }, async () => {
    await layer.runStatement(subscribe("s", "box", "WITH (command = 'ls')"));
    await layer.runStatement(subscribe("elsewhere", "other"));
    await queue(layer, "a", 1);
    assert.deepEqual(await next(), ["s", "ls", "/a", 1]);

    await layer.runStatement("ALTER TARGET box OPTIONS (path = '/c')");
    await sleep(1500);
    await queue(layer, "a", 2);
    assert.deepEqual(await next(), ["s", "ls", "/c", 2]);

    await layer.runStatement("DROP SUBSCRIPTION s");
    await sleep(1500);
    await layer.runStatement(subscribe("again"));
    await queue(layer, "a", 3);
    assert.deepEqual(await next(), ["again", null, "/c", 3]);
  });
  assert.deepEqual(delivered, []);
});

test("a rejection is a failed attempt, and parks the key", async (t) => {
  const layer = await connect(t, "fails");
  const attempts: number[] = [];
  const deliver: Deliver = async (_, lease) => {
    if (lease.key !== "a") return;
    attempts.push(lease.attempt);
    throw new TypeError("no such file");
  };
  await layer.runStatement(subscribe("s"));
  await serving(layer, deliver, {}, async () => {
    await queue(layer, "a", 1);
    await queue(layer, "b", 1);
    await until(async () => (await key(layer))?.status === "parked");
  });
  assert.deepEqual(attempts, [1, 2]);
  assert.equal((await key(layer, "b"))?.lag, 0);
  const [parked] = await layer.select("SELECT data FROM log WHERE _event = 'system.key.parked'");
  assert.match(JSON.stringify(parked), /TypeError: no such file/);
});

test("a long delivery keeps its lease", async (t) => {
  const layer = await connect(t, "long");
  const done: number[] = [];
  const deliver: Deliver = async (_, lease) => {
    await sleep(2500);
    done.push(lease.attempt);
  };
  await layer.runStatement(subscribe("s"));
  await serving(layer, deliver, { lease: 1 }, async () => {
    await queue(layer, "a", 1);
    await until(async () => done.length > 0 && (await key(layer))?.lag === 0);
  });
  assert.deepEqual(done, [1]);
});

test("losing the lease aborts the delivery", async (t) => {
  const layer = await connect(t, "lost");
  let signal: AbortSignal | undefined;
  const deliver: Deliver = async (_, __, given) => {
    signal = given;
    await sleep(60_000, undefined, { signal: given });
  };
  await layer.runStatement(subscribe("s"));
  await serving(layer, deliver, { lease: 1 }, async () => {
    await queue(layer, "a", 1);
    await until(() => signal);
    await layer.runStatement("DROP SUBSCRIPTION s");
    await until(() => signal?.aborted);
  });
});

test("stopping gives the key back", async (t) => {
  const layer = await connect(t, "stops");
  let started = false;
  const deliver: Deliver = async (_, __, signal) => {
    started = true;
    await sleep(60_000, undefined, { signal });
  };
  await layer.runStatement(subscribe("s"));
  await serving(layer, deliver, {}, async () => {
    await queue(layer, "a", 1);
    await until(() => started);
    assert.equal((await key(layer))?.leased_by, layer.worker);
  });
  const freed = await key(layer);
  assert.deepEqual([freed?.leased_by, freed?.attempts, freed?.lag], [null, 0, 1]);
});

test("the client says what was refused", async (t) => {
  const layer = await connect(t, "refused");
  await assert.rejects(layer.runStatement("SELECT * FROM nope"), StatementFailed);
  await layer.runStatement(subscribe("s"));
  await queue(layer, "a", 1);
  const [lease] = await layer.take("s", { lease: 60 });
  assert.ok(lease);
  await layer.ack(lease);
  await assert.rejects(layer.extend(lease, 60), LeaseEnded);
});
