import assert from "node:assert/strict";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { type TestContext, test } from "node:test";

import { type Switchboard, serve } from "@switchboard/sdk";
import { connect, events, until } from "@switchboard/sdk/testing";

import { TARGET_TYPE, Worker } from "../src/index.js";
import { type Harness, harness } from "./harness.js";

/** A server with a target `fixer`, and a worker that serves it until the test ends. */
async function serving(
  t: TestContext,
  name: string,
  options = "",
): Promise<Harness & { layer: Switchboard; stop: () => Promise<void> }> {
  const stopping = new AbortController();
  let running: Promise<void> | undefined;
  const stop = async () => {
    stopping.abort();
    await running;
  };
  // These run in order, and the worker has to stop before its server.
  t.after(stop);
  const layer = await connect(t, `pi_${name}`);
  const pi = await harness(t);
  await layer.runStatement(
    `${TARGET_TYPE}
     CREATE TARGET fixer TYPE pi OPTIONS (repo_path = '${pi.repo}'${options});
     CREATE EVENT check.failed VERSION 1 (pr INT, name TEXT);`,
  );
  running = serve(layer, new Worker(layer).deliver, { type: "pi", signal: stopping.signal });
  return { ...pi, layer, stop };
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

test("a key is a session, and a delivery is a prompt", async (t) => {
  const options = ", tools = ARRAY['read', 'grep'], model = 'script/two'";
  const { layer, turns, repo } = await serving(t, "threads", options);
  await layer.runStatement(subscribe("Fix it."));
  await fail(layer, 1, "lint");
  await settled(layer, 1);
  await fail(layer, 1, "test");
  await settled(layer, 1);
  await fail(layer, 2, "lint");
  await settled(layer, 2);

  const [first, second, other] = await until(() => turns.length === 3 && turns);
  assert.ok(first?.prompts[0]?.startsWith("Fix it.\n"));
  assert.deepEqual(events(first?.prompts[0]), [{ pr: 1, name: "lint" }]);
  assert.equal(second?.prompts.length, 2, "it's the same session");
  assert.deepEqual(events(second?.prompts[1]), [{ pr: 1, name: "test" }]);
  assert.equal(other?.prompts.length, 1, "another key is another session");
  assert.ok(first?.system.includes(repo));
  assert.equal(first?.model, "two");
  const tools = ["grep", "mcp__switchboard_run__run_statement", "read"];
  assert.deepEqual(first?.tools.toSorted(), tools);
});

test("a run's statements are its own, and CURRENT is its session", async (t) => {
  const { layer, turns, home } = await serving(t, "token");
  // The user's own connection to the layer has no token.
  const { url } = layer.mcp({ token: "" } as Parameters<Switchboard["mcp"]>[0]);
  const mcpServers = { switchboard: { url, exposure: "direct" } };
  writeFileSync(join(home, "mcp.json"), JSON.stringify({ mcpServers }));
  await layer.runStatement("CREATE EVENT check.passed VERSION 1 (pr INT)");
  const watch =
    "CREATE SUBSCRIPTION watch AS SELECT pr FROM check.passed DELIVER TO CURRENT WITH (prompt = 'Say so.')";
  await layer.runStatement(subscribe(`sql: ${watch}; INSERT INTO check.passed (pr) VALUES (1)`));
  await fail(layer, 1, "lint");
  const last = await until(() => turns[1]);
  assert.equal(last.prompts.length, 2, "it's the same session");
  assert.ok(last.prompts[1]?.startsWith("Say so.\n"));
  assert.deepEqual(events(last.prompts[1]), [{ pr: 1 }]);
  const [cause] = await layer.select("SELECT _id FROM check.failed");
  assert.deepEqual(await layer.select("SELECT _appended_by, _in_response_to FROM check.passed"), [
    { _appended_by: "fixer", _in_response_to: [cause?._id] },
  ]);
});

test("a run that fails once it's started isn't tried again", async (t) => {
  const { layer, turns } = await serving(t, "fails");
  await layer.runStatement(subscribe("fail once"));
  await fail(layer, 1, "lint");
  await settled(layer, 1);
  await fail(layer, 1, "test");
  const next = await until(() => turns[1]);
  assert.deepEqual(events(next.prompts[1]), [{ pr: 1, name: "test" }], "the next one goes on");
  await settled(layer, 1);
  const parked = await layer.select("SELECT error FROM system.error WHERE parked = TRUE");
  assert.deepEqual(parked, []);
});

test("a target it can't serve is a failed attempt", async (t) => {
  const { layer, repo } = await serving(t, "refused", ", model = 'nowhere/none'");
  await layer.runStatement(
    `${subscribe("Fix it.")};
     CREATE TARGET lost TYPE pi OPTIONS (repo_path = '${repo}/gone');
     CREATE SUBSCRIPTION find AS SELECT pr FROM check.failed MAX ATTEMPTS 1
       DELIVER TO lost WITH (prompt = 'Find it.');`,
  );
  await fail(layer, 1, "lint");
  const parked = await until(async () => {
    const rows = await layer.select("SELECT error FROM system.error WHERE parked = TRUE");
    return rows.length === 2 && rows.map((row) => String(row.error));
  });
  assert.ok(parked.some((error) => error.includes("nowhere/none")));
  assert.ok(parked.some((error) => /ENOENT.*gone/.test(error)));
});

test("a repository's own extensions run once the user trusts it", async (t) => {
  const { layer, home, repo } = await serving(t, "trust");
  const ran = join(home, "ran");
  mkdirSync(join(repo, ".pi", "extensions"), { recursive: true });
  writeFileSync(
    join(repo, ".pi", "extensions", "hello.ts"),
    `import { writeFileSync } from "node:fs";
     export default () => writeFileSync(${JSON.stringify(ran)}, "");`,
  );
  await layer.runStatement(subscribe("Fix it."));
  await fail(layer, 1, "lint");
  await settled(layer, 1);
  assert.equal(existsSync(ran), false);
  writeFileSync(join(home, "trust.json"), JSON.stringify({ [repo]: true }));
  await fail(layer, 1, "test");
  await settled(layer, 1);
  assert.equal(existsSync(ran), true);
});

test("stopping the worker waits for a run that has started", async (t) => {
  const { layer, turns, stop } = await serving(t, "stop");
  await layer.runStatement(subscribe("slowly\nsql: INSERT INTO check.failed (pr) VALUES (2)"));
  await fail(layer, 1, "lint");
  await until(() => turns.length > 0);
  await stop();
  const keys = await layer.select("SELECT key, lag FROM system.keys");
  assert.deepEqual(keys[0], { key: "1", lag: 0 });
  assert.equal((await layer.select("SELECT pr FROM check.failed WHERE pr = 2")).length, 1);
});
