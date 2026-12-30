import { type Switchboard, serve } from "@switchboard/sdk";
import { connect, events, until } from "@switchboard/sdk/testing";
import assert from "node:assert/strict";
import { readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { type TestContext, test } from "node:test";

import { TARGET_TYPE, Worker } from "../src/index.js";
import { type Harness, harness } from "./harness.js";

/** A server with a target `fixer`, and a worker that serves it until the test ends. */
async function serving(t: TestContext, name: string): Promise<Harness & { layer: Switchboard }> {
  const stop = new AbortController();
  let running: Promise<void> | undefined;
  // These run in order, and the worker has to stop before its server.
  t.after(async () => {
    stop.abort();
    await running;
  });
  const layer = await connect(t, `codex_${name}`);
  const codex = await harness(t, name);
  await layer.runStatement(
    `${TARGET_TYPE}
     CREATE TARGET fixer TYPE codex OPTIONS (repo_path = '${codex.repo}', sandbox = 'read-only');
     CREATE EVENT check.failed VERSION 1 (pr INT, name TEXT);`,
  );
  const { deliver } = new Worker(layer, codex.options);
  running = serve(layer, deliver, { type: "codex", signal: stop.signal });
  return { ...codex, layer };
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

test("a key is a thread, and a delivery is a turn", async (t) => {
  const { layer, turns, starts, repo } = await serving(t, "threads");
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
  assert.equal(second?.prompts.length, 2, "it's the same thread");
  assert.deepEqual(events(second?.prompts[1]), [{ pr: 1, name: "test" }]);
  assert.equal(other?.prompts.length, 1, "another key is another thread");
  const args = starts()[0]?.args.join(" ");
  assert.ok(args?.includes(`--sandbox read-only --cd ${repo}`));
});

test("a run's statements are its own, and CURRENT is its thread", async (t) => {
  const { layer, turns } = await serving(t, "token");
  await layer.runStatement("CREATE EVENT check.passed VERSION 1 (pr INT)");
  const watch =
    "CREATE SUBSCRIPTION watch AS SELECT pr FROM check.passed DELIVER TO CURRENT WITH (prompt = 'Say so.')";
  await layer.runStatement(subscribe(`sql: ${watch}; INSERT INTO check.passed (pr) VALUES (1)`));
  await fail(layer, 1, "lint");
  const last = await until(() => turns()[1]);
  assert.equal(last.prompts.length, 2, "it's the same thread");
  assert.ok(last.prompts[1]?.startsWith("Say so.\n"));
  assert.deepEqual(events(last.prompts[1]), [{ pr: 1 }]);
  const [cause] = await layer.select("SELECT _id FROM check.failed");
  assert.deepEqual(await layer.select("SELECT _appended_by, _in_response_to FROM check.passed"), [
    { _appended_by: "fixer", _in_response_to: [cause?._id] },
  ]);
});

test("subscriptions that name one thread take turns in it", async (t) => {
  const { layer, turns } = await serving(t, "named");
  for (const name of ["one", "two"]) {
    await layer.runStatement(
      `CREATE SUBSCRIPTION ${name} AS SELECT pr, name FROM check.failed
       DELIVER TO fixer WITH (prompt = 'Fix it.', thread_id = 'ci')`,
    );
  }
  await fail(layer, 1, "lint");
  await settled(layer, 2);
  const taken = await until(() => turns().length === 2 && turns());
  assert.deepEqual(
    taken.map(({ prompts }) => prompts.length),
    [1, 2],
  );
});

test("a turn that fails once it's started isn't tried again", async (t) => {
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

test("a turn that Codex refuses to start is a failed attempt", async (t) => {
  const { layer, turns, starts, repo } = await serving(t, "refused");
  await layer.runStatement(subscribe("Fix it."));
  await fail(layer, 1, "lint");
  await settled(layer, 1);
  await until(() => turns().length === 1);
  // Codex loses the thread that the worker's state still has.
  rmSync(join(repo, "..", "sessions"), { recursive: true, force: true });
  await fail(layer, 1, "test");
  await until(
    async () => (await layer.select("SELECT status FROM system.keys"))[0]?.status === "parked",
  );
  assert.equal(starts().length, 3, "it's tried again");
  assert.equal(turns().length, 1);
});

test("a target it can't serve parks the key, and says why", async (t) => {
  const { layer, turns } = await serving(t, "target");
  await layer.runStatement("ALTER TARGET fixer OPTIONS (sandbox = 'none')");
  await layer.runStatement(subscribe("Fix it."));
  await fail(layer, 1, "lint");
  const [parked] = await until(async () => {
    const rows = await layer.select("SELECT error FROM system.error WHERE parked = TRUE");
    return rows.length > 0 && rows;
  });
  assert.match(String(parked?.error), /`sandbox` of fixer has to be one of/);
  assert.deepEqual(turns(), []);
});

test("stopping the worker waits for a turn that has started", async (t) => {
  const layer = await connect(t, "codex_stop");
  const { repo, options, turns } = await harness(t, "stop");
  await layer.runStatement(
    `${TARGET_TYPE}
     CREATE TARGET fixer TYPE codex OPTIONS (repo_path = '${repo}');
     CREATE EVENT check.failed VERSION 1 (pr INT, name TEXT);`,
  );
  await layer.runStatement(subscribe("slowly\nsql: INSERT INTO check.failed (pr) VALUES (2)"));
  const stop = new AbortController();
  const { deliver } = new Worker(layer, options);
  const running = serve(layer, deliver, { type: "codex", signal: stop.signal });
  await fail(layer, 1, "lint");
  await until(() => turns().length > 0);
  stop.abort();
  await running;
  const keys = await layer.select("SELECT key, lag FROM system.keys");
  assert.deepEqual(keys[0], { key: "1", lag: 0 });
  assert.equal((await layer.select("SELECT pr FROM check.failed WHERE pr = 2")).length, 1);
});
