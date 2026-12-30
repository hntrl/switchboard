import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { type TestContext, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";

import { ZodError } from "zod";

import {
  type Deliver,
  LeaseEnded,
  StatementFailed,
  Switchboard,
  Turns,
  serve,
  threadId,
} from "../src/index.js";
import * as testing from "./testing.js";
import { callTool, proxy, until } from "./testing.js";

/** A server with an event and two targets. */
async function connect(t: TestContext, database: string): Promise<Switchboard> {
  const layer = await testing.connect(t, database);
  await setUp(layer);
  return layer;
}

const setUp = (layer: Switchboard) =>
  layer.runStatement(
    `CREATE EVENT job.queued VERSION 1 (k TEXT, n INT);
     CREATE TARGET TYPE shell VERSION 1
       TARGET OPTIONS (path TEXT NOT NULL) SUBSCRIPTION OPTIONS (command TEXT);
     CREATE TARGET box TYPE shell OPTIONS (path = '/a');
     CREATE TARGET other TYPE shell OPTIONS (path = '/b');`,
  );

const subscribe = (name: string, target = "box", clauses = "") =>
  `CREATE SUBSCRIPTION ${name} AS SELECT k, n FROM job.queued PARTITION BY k
   MAX ATTEMPTS 2 RETRY AFTER 0 SECONDS DELIVER TO ${target} ${clauses}`;

const queue = (layer: Switchboard, k: string, n: number) =>
  layer.runStatement(`INSERT INTO job.queued (k, n) VALUES ('${k}', ${n})`);

const key = async (layer: Switchboard, k = "a") =>
  (await layer.select(`SELECT * FROM system.keys WHERE key = '${k}'`))[0];

/** Returns a function that waits for the worker's next whole read of the catalog. */
function watchReads(layer: Switchboard): () => Promise<unknown> {
  const run = layer.runStatement.bind(layer);
  let count = 0;
  layer.runStatement = async (sql) => {
    const results = await run(sql);
    if (sql.includes("FROM system.targets ")) count += 1;
    return results;
  };
  return () => {
    const before = count;
    return until(() => count > before);
  };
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
  const deliver: Deliver = async ({ name, target }, { options, events, ack }) => {
    delivered.push([name, options.command, target.options.path, events[0]?.n]);
    await ack();
  };
  const next = () => until(() => delivered.shift());
  const reads = watchReads(layer);
  // Before the worker, or its read for one of these could pass for the next one's.
  await layer.runStatement(subscribe("s", "box", "WITH (command = 'ls')"));
  await layer.runStatement(subscribe("elsewhere", "other"));
  await serving(layer, deliver, { targets: ["box"] }, async () => {
    await queue(layer, "a", 1);
    assert.deepEqual(await next(), ["s", "ls", "/a", 1]);

    const altered = reads();
    await layer.runStatement("ALTER TARGET box OPTIONS (path = '/c')");
    await altered;
    await queue(layer, "a", 2);
    assert.deepEqual(await next(), ["s", "ls", "/c", 2]);

    const dropped = reads();
    await layer.runStatement("DROP SUBSCRIPTION s");
    await dropped;
    await layer.runStatement(subscribe("again"));
    await queue(layer, "a", 3);
    assert.deepEqual(await next(), ["again", null, "/c", 3]);
  });
  assert.deepEqual(delivered, []);
});

test("it follows the catalog after its streams are cut, and asks for nothing between", async (t) => {
  const url = await testing.start(t, "streams");
  const layer = new Switchboard(url);
  await setUp(layer);
  const line = await proxy(t, url);
  const worker = new Switchboard(line.url);
  const sent: string[] = [];
  const run = worker.runStatement.bind(worker);
  worker.runStatement = (sql) => {
    sent.push(sql);
    return run(sql);
  };
  const delivered: unknown[] = [];
  const deliver: Deliver = async ({ name }, { events, ack }) => {
    delivered.push([name, events[0]?.n]);
    await ack();
  };
  const next = () => until(() => delivered.shift());
  /** Waits until the worker has read the catalog and gone quiet, and says that it stays so. */
  const idle = async () => {
    for (let before = -1; before !== sent.length; await sleep(1000)) before = sent.length;
    const before = sent.length;
    await sleep(2500);
    assert.equal(sent.length, before, "an idle worker doesn't read the catalog");
  };
  await serving(worker, deliver, { targets: ["box"] }, async () => {
    await layer.runStatement(subscribe("s"));
    await queue(layer, "a", 1);
    assert.deepEqual(await next(), ["s", 1]);
    await idle();

    line.cut();
    await layer.runStatement(subscribe("missed"));
    await layer.runStatement("DROP SUBSCRIPTION s");
    line.mend();
    await queue(layer, "a", 2);
    assert.deepEqual(await next(), ["missed", 2]);
    await idle();

    // It's another target's from here on, and then this one's again.
    await layer.runStatement(subscribe("missed", "other").replace("CREATE", "ALTER"));
    await idle();
    await queue(layer, "a", 3);
    await sleep(500);
    assert.deepEqual(delivered, []);
    await layer.runStatement(subscribe("missed").replace("CREATE", "ALTER"));
    assert.deepEqual(await next(), ["missed", 3]);

    await layer.runStatement("DROP SUBSCRIPTION missed");
    await layer.runStatement(subscribe("again"));
    await queue(layer, "a", 4);
    assert.deepEqual(await next(), ["again", 4]);
  });
  assert.deepEqual(delivered, []);
});

test("streams that miss three heartbeats are opened again, and the catalog is read", async (t) => {
  const streamed: unknown[] = [];
  let reads = 0;
  const server = createServer(async (request, response) => {
    const { method, params } = JSON.parse((await request.toArray()).join(""));
    if (method === "events/stream") {
      assert.equal(request.headers["mcp-name"], params.name);
      streamed.push(params.name);
      const active = { method: "notifications/events/active", params: { heartbeatMs: 100 } };
      response.setHeader("content-type", "text/event-stream");
      response.write(`data: ${JSON.stringify(active)}\n\n`);
      return;
    }
    assert.equal(streamed.length % 6, 0, "every stream is open before the catalog is read");
    if (params.arguments.sql.includes("FROM system.targets ")) reads += 1;
    const structuredContent = { results: [{ rows: [], truncated: false }] };
    response.end(JSON.stringify({ result: { isError: false, structuredContent } }));
  });
  t.after(() => server.close());
  await once(server.listen(0, "127.0.0.1"), "listening");
  const { port } = server.address() as AddressInfo;
  const layer = new Switchboard(`http://127.0.0.1:${port}`);
  await serving(
    layer,
    async () => {},
    {},
    async () => {
      await until(() => reads === 2);
    },
  );
  assert.equal(new Set(streamed).size, 6);
  assert.equal(streamed.length, 12);
});

test("a subscription never gets options its target had before it", async (t) => {
  const layer = await connect(t, "options");
  const run = layer.runStatement.bind(layer);
  let isFirst = true;
  // The catalog changes while the worker is reading it.
  layer.runStatement = async (sql) => {
    const results = await run(sql);
    if (isFirst && /FROM system\.(targets|subscriptions) /.test(sql)) {
      isFirst = false;
      await run("ALTER TARGET box OPTIONS (path = '/c')");
      await run(subscribe("s"));
      await queue(layer, "a", 1);
    }
    return results;
  };
  const paths: unknown[] = [];
  const deliver: Deliver = async ({ target }, { ack }) => {
    paths.push(target.options.path);
    await ack();
  };
  await serving(layer, deliver, {}, async () => {
    await until(() => paths.length > 0);
  });
  assert.deepEqual(paths, ["/c"]);
});

test("a rejection is a failed attempt, and parks the key", async (t) => {
  const layer = await connect(t, "fails");
  const attempts: number[] = [];
  const deliver: Deliver = async (_, lease) => {
    if (lease.key !== "a") return lease.ack();
    attempts.push(lease.attempt);
    throw new TypeError("no such file");
  };
  await layer.runStatement(subscribe("s"));
  await serving(layer, deliver, {}, async () => {
    await queue(layer, "a", 1);
    await queue(layer, "b", 1);
    await until(async () => (await key(layer))?.status === "parked");
    await until(async () => (await key(layer, "b"))?.lag === 0);
  });
  assert.deepEqual(attempts, [1, 2]);
  const [parked] = await layer.select("SELECT data FROM log WHERE _event = 'system.key.parked'");
  assert.match(JSON.stringify(parked), /TypeError: no such file/);
});

test("ending without an ack is a failed attempt", async (t) => {
  const layer = await connect(t, "forgets");
  await layer.runStatement(subscribe("s"));
  await serving(
    layer,
    async () => {},
    {},
    async () => {
      await queue(layer, "a", 1);
      await until(async () => (await key(layer))?.status === "parked");
    },
  );
  const [parked] = await layer.select("SELECT data FROM log WHERE _event = 'system.key.parked'");
  assert.match(JSON.stringify(parked), /without an ack/);
});

test("the key goes on after the ack, and the run keeps its token", async (t) => {
  const layer = await connect(t, "acks");
  await layer.runStatement("CREATE EVENT job.done VERSION 1 (n INT)");
  await layer.runStatement(subscribe("s"));
  const attempts: number[] = [];
  const answers: boolean[] = [];
  const tokens: string[] = [];
  const deliver: Deliver = async (_, { attempt, token, events, ack }) => {
    attempts.push(attempt);
    tokens.push(token);
    await ack();
    if (events[0]?.n !== 1) return;
    await until(() => tokens.length === 2);
    // Longer than its lease was.
    await sleep(2500);
    const sql = "INSERT INTO job.done (n) VALUES (1)";
    answers.push((await callTool(layer.mcp({ token }), sql)).isError);
    throw new Error("a run that fails isn't delivered again");
  };
  await serving(layer, deliver, { lease: 1 }, async () => {
    await queue(layer, "a", 1);
    await queue(layer, "a", 2);
    await until(() => answers.length > 0);
  });
  assert.deepEqual([attempts, answers], [[1, 1], [false]]);
  assert.deepEqual((await key(layer))?.lag, 0);
  const late = await callTool(layer.mcp({ token: tokens[0] ?? "" }), "SELECT 1 FROM job.done");
  assert.equal(late.isError, true, "the token ended with the run");
});

test("a long delivery keeps its lease", async (t) => {
  const layer = await connect(t, "long");
  const done: number[] = [];
  const deliver: Deliver = async (_, lease) => {
    await sleep(2500);
    await lease.ack();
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

test("stopping lets an ack through, and waits for the run", async (t) => {
  const layer = await connect(t, "drains");
  await layer.runStatement(subscribe("s"));
  const stop = new AbortController();
  const ack = layer.ack.bind(layer);
  layer.ack = async (lease) => {
    stop.abort();
    await sleep(100);
    await ack(lease);
  };
  let ran = false;
  const deliver: Deliver = async (_, lease, signal) => {
    await lease.ack();
    await sleep(500, undefined, { signal });
    ran = true;
  };
  await queue(layer, "a", 1);
  await serve(layer, deliver, { type: "shell", signal: stop.signal });
  assert.equal(ran, true);
  assert.equal((await key(layer))?.lag, 0);
});

test("the client says what was refused", async (t) => {
  const layer = await connect(t, "refused");
  await assert.rejects(layer.runStatement("SELECT * FROM nope"), StatementFailed);
  await layer.runStatement(subscribe("s"));
  await queue(layer, "a", 1);
  const [lease] = await layer.take("s", { lease: 60 });
  assert.ok(lease);
  await layer.ack(lease);
  await layer.extend(lease, 60);
  await layer.release(lease);
  await assert.rejects(layer.extend(lease, 60), LeaseEnded);
});

test("an answer of another shape is an error", async (t) => {
  let answer: object = {};
  const server = createServer((_, response) => response.end(JSON.stringify(answer)));
  t.after(() => server.close());
  await once(server.listen(0, "127.0.0.1"), "listening");
  const address = server.address();
  assert.ok(address && typeof address === "object");
  const layer = new Switchboard(`http://127.0.0.1:${address.port}`);
  await assert.rejects(layer.take("s", { lease: 60 }), ZodError);
  answer = { result: { leases: [{ lease: "l", key: 1 }] } };
  await assert.rejects(layer.take("s", { lease: 60 }), ZodError);
  answer = { result: { isError: false } };
  await assert.rejects(layer.runStatement("SELECT 1"), ZodError);
  answer = { error: { code: -32001, message: "ended" } };
  await assert.rejects(layer.take("s", { lease: 60 }), LeaseEnded);
});

test("a run's own statements come back to its key", async (t) => {
  const layer = await connect(t, "token");
  await layer.runStatement("CREATE EVENT job.checked VERSION 1 (n INT)");
  await layer.runStatement(subscribe("s"));
  const delivered: unknown[] = [];
  const threads = new Set<string>();
  const deliver: Deliver = async ({ name }, lease) => {
    const { key, token, events, ack } = lease;
    if (name === "s") {
      const sql = `CREATE SUBSCRIPTION watch AS SELECT n FROM job.checked DELIVER TO CURRENT;
                   INSERT INTO job.checked (n) VALUES (2)`;
      assert.equal((await callTool(layer.mcp({ token }), sql)).isError, false);
    }
    threads.add(await threadId(lease));
    delivered.push([name, key, events[0]?.n]);
    await ack();
  };
  await serving(layer, deliver, {}, async () => {
    await queue(layer, "a", 1);
    await until(() => delivered.length === 2);
  });
  assert.deepEqual(delivered, [
    ["s", "a", 1],
    ["watch", "a", 2],
  ]);
  assert.equal(threads.size, 1);
  const [checked] = await layer.select("SELECT _appended_by, _in_response_to FROM job.checked");
  const [job] = await layer.select("SELECT _id FROM job.queued");
  assert.deepEqual(checked, { _appended_by: "box", _in_response_to: [job?._id] });
});

test("a thread is one caller's at a time", async () => {
  const turns = new Turns();
  const never = new AbortController().signal;
  const order: string[] = [];
  const end = await turns.take("a", never);
  const second = turns.take("a", never).then((end) => {
    order.push("second");
    end();
  });
  const stop = new AbortController();
  const stopped = assert.rejects(turns.take("a", stop.signal));
  const last = turns.take("a", never).then((end) => {
    order.push("last");
    end();
  });
  (await turns.take("b", never))();
  stop.abort();
  await stopped;
  assert.deepEqual(order, [], "the first still has it");
  end();
  await Promise.all([second, last]);
  assert.deepEqual(order, ["second", "last"]);
});

test("a thread's id is the option's, or stands for it, or is the key's own", async () => {
  const id = (origin: string, thread_id: string | null) => {
    const rest = { attempt: 1, leasedUntil: "", positions: [], events: [] };
    return threadId({ id: "", token: "", key: "a", origin, options: { thread_id }, ...rest });
  };
  // Python's uuid5(uuid5(NAMESPACE_URL, "switchboard:s"), "a").
  assert.equal(await id("s", null), "8bc23dbc-50ba-5b7e-aa70-a61ad2a8b2df");
  assert.equal(await id("s", "a"), "21b3c78f-ba06-5a22-899e-018d75b22097");
  assert.equal(await id("other", "a"), await id("s", "a"));
  assert.equal(
    await id("s", "0197A3C0-7E1D-7C0B-8F0E-3B1F2A4C5D6E"),
    "0197a3c0-7e1d-7c0b-8f0e-3b1f2a4c5d6e",
  );
});
