import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { type TestContext, test } from "node:test";

import { type Switchboard, serve } from "@switchboard/sdk";
import { connect, events, until } from "@switchboard/sdk/testing";

import { TARGET_TYPE, Worker } from "../src/index.js";
import { type Harness, LIVE, harness } from "./harness.js";

/** A server with a target `fixer`, and a worker that serves it until the test ends. */
async function serving(t: TestContext, name: string): Promise<Harness & { layer: Switchboard }> {
  const stop = new AbortController();
  let running: Promise<void> | undefined;
  // These run in order, and the worker has to stop before its server.
  t.after(async () => {
    stop.abort();
    await running;
  });
  const layer = await connect(t, `claude_${name}`);
  const claude = await harness(t);
  await layer.runStatement(
    `${TARGET_TYPE}
     CREATE TARGET fixer TYPE claude OPTIONS (repo_path = '${claude.repo}',
       allowed_tools = ARRAY['Read', 'Grep']);
     CREATE EVENT check.failed VERSION 1 (pr INT, name TEXT);`,
  );
  const { deliver } = new Worker(layer, claude.options);
  running = serve(layer, deliver, { type: "claude", signal: stop.signal });
  return { ...claude, layer };
}

const subscribe = (prompt: string) =>
  `CREATE SUBSCRIPTION fix AS SELECT pr, name FROM check.failed PARTITION BY pr
   MAX ATTEMPTS 2 RETRY AFTER 0 SECONDS DELIVER TO fixer WITH (prompt = '${prompt.replaceAll("'", "''")}')`;

const fail = (layer: Switchboard, pr: number, name: string) =>
  layer.runStatement(`INSERT INTO check.failed (pr, name) VALUES (${pr}, '${name}')`);

/** Waits until nothing is queued or leased. The last runs may still be going. */
const settled = (layer: Switchboard, keys: number) =>
  until(async () => {
    const rows = await layer.select("SELECT lag, status FROM system.keys");
    return rows.length === keys && rows.every((row) => row.lag === 0 && row.status === "idle");
  });

test("the spec declares the same target type", () => {
  const spec = readFileSync(new URL("../../../../docs/spec.md", import.meta.url), "utf8");
  assert.ok(spec.includes(TARGET_TYPE));
});

test("a key is a session, and a delivery is a query", async (t) => {
  const { layer, turns, repo } = await serving(t, "threads");
  await layer.runStatement(subscribe("Fix it."));
  await fail(layer, 1, "lint");
  await settled(layer, 1);
  await fail(layer, 1, "test");
  await settled(layer, 1);
  await fail(layer, 2, "lint");
  await settled(layer, 2);

  const [first, second, other] = await until(() => turns().length === 3 && turns());
  assert.ok(first?.prompts[0]?.startsWith("Fix it.\n"));
  assert.deepEqual(events(first?.prompts[0]), [{ pr: 1, name: "lint" }]);
  assert.equal(second?.prompts.length, 2, "it's the same session");
  assert.deepEqual(events(second?.prompts[1]), [{ pr: 1, name: "test" }]);
  assert.equal(other?.prompts.length, 1, "another key is another session");
  if (!LIVE) {
    const tools = "mcp__switchboard__run_statement,Read,Grep";
    assert.deepEqual([first?.cwd, first?.tools, first?.mode], [repo, tools, "dontAsk"]);
  }
});

test("a run's statements are its own, and CURRENT is its session", async (t) => {
  const { layer, turns } = await serving(t, "token");
  await layer.runStatement("CREATE EVENT check.passed VERSION 1 (pr INT)");
  const watch =
    "CREATE SUBSCRIPTION watch AS SELECT pr FROM check.passed DELIVER TO CURRENT WITH (prompt = 'Say so.')";
  await layer.runStatement(subscribe(`sql: ${watch}; INSERT INTO check.passed (pr) VALUES (1)`));
  await fail(layer, 1, "lint");
  const last = await until(() => turns()[1]);
  assert.equal(last.prompts.length, 2, "it's the same session");
  assert.ok(last.prompts[1]?.startsWith("Say so.\n"));
  assert.deepEqual(events(last.prompts[1]), [{ pr: 1 }]);
  const [cause] = await layer.select("SELECT _id FROM check.failed");
  assert.deepEqual(await layer.select("SELECT _appended_by, _in_response_to FROM check.passed"), [
    { _appended_by: "fixer", _in_response_to: [cause?._id] },
  ]);
});

test("a query that fails once it's started isn't tried again", async (t) => {
  const { layer, turns } = await serving(t, "fails");
  await layer.runStatement(subscribe("fail once"));
  await fail(layer, 1, "lint");
  await settled(layer, 1);
  await fail(layer, 1, "test");
  const next = await until(() => turns()[1]);
  assert.deepEqual(events(next.prompts[1]), [{ pr: 1, name: "test" }], "the next one goes on");
  await settled(layer, 1);
  const parked = await layer.select("SELECT error FROM system.error WHERE parked = TRUE");
  assert.deepEqual(parked, []);
});

test("stopping the worker waits for a query that has started", async (t) => {
  const layer = await connect(t, "claude_stop");
  const { repo, options, turns } = await harness(t);
  await layer.runStatement(
    `${TARGET_TYPE}
     CREATE TARGET fixer TYPE claude OPTIONS (repo_path = '${repo}');
     CREATE EVENT check.failed VERSION 1 (pr INT, name TEXT);`,
  );
  await layer.runStatement(subscribe("slowly\nsql: INSERT INTO check.failed (pr) VALUES (2)"));
  const stop = new AbortController();
  const { deliver } = new Worker(layer, options);
  const running = serve(layer, deliver, { type: "claude", signal: stop.signal });
  await fail(layer, 1, "lint");
  await until(() => turns().length > 0);
  stop.abort();
  await running;
  const keys = await layer.select("SELECT key, lag FROM system.keys");
  assert.deepEqual(keys[0], { key: "1", lag: 0 });
  assert.equal((await layer.select("SELECT pr FROM check.failed WHERE pr = 2")).length, 1);
});
