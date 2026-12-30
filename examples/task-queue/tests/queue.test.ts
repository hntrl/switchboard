import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { readFile } from "node:fs/promises";
import { execPath } from "node:process";
import { type TestContext, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";

import { Switchboard } from "@switchboard/sdk";
import { start, until } from "@switchboard/sdk/testing";

import { type Claim, TASKS, addTask, available, claim, complete, renew } from "../src/queue.ts";

const read = (path: string) => readFile(new URL(path, import.meta.url), "utf8");

async function connect(t: TestContext, database: string): Promise<Switchboard> {
  const layer = new Switchboard(await start(t, `queue_${database}`));
  await layer.runStatement(await read("../schema.sql"));
  return layer;
}

/** Claims a task for a moment, and waits for that to be over. */
async function lapse(layer: Switchboard, task: string, agent: string): Promise<Claim> {
  const lapsed = await claim(layer, task, agent, 0.5);
  assert.ok(lapsed);
  await sleep(600);
  return lapsed;
}

test("of agents that race for a task, one gets it", async (t) => {
  const layer = await connect(t, "race");
  const agents = Array.from({ length: 10 }, (_, n) => `agent-${n}`);
  for (let round = 0; round < 10; round++) {
    const task = await addTask(layer, `round ${round}`);
    const claims = await Promise.all(agents.map((agent) => claim(layer, task, agent, 60)));
    const [winner, ...others] = claims.flatMap((won, n) => (won ? [{ ...won, n }] : []));
    assert.ok(winner);
    assert.deepEqual(others, []);
    const [row] = await layer.select(`SELECT agent, claim FROM tasks WHERE task = '${task}'`);
    assert.deepEqual(row, { agent: agents[winner.n], claim: winner.id });
  }
});

test("a claim that runs out can be taken over, and then the old one does nothing", async (t) => {
  const layer = await connect(t, "takeover");
  const task = await addTask(layer, "Tidy up Ada's README");
  const ada = await lapse(layer, task, "ada");
  assert.deepEqual(
    (await available(layer)).map(({ agent }) => agent),
    ["ada"],
  );
  const bob = await claim(layer, task, "bob", 60);
  assert.ok(bob);
  assert.deepEqual(await available(layer), []);
  const before = await layer.select(TASKS);
  assert.equal(await complete(layer, ada), false);
  assert.equal(await renew(layer, ada, 600), false);
  assert.equal(await claim(layer, task, "ada", 600), undefined);
  assert.deepEqual(await layer.select(TASKS), before);
  assert.equal(await complete(layer, bob), true);
  const [row] = await layer.select(TASKS);
  assert.deepEqual([row?.status, row?.agent], ["completed", "bob"]);
});

test("a claim that ran out is over, even if nobody else wants the task", async (t) => {
  const layer = await connect(t, "late");
  const task = await addTask(layer, "Bump the date library");
  const late = await lapse(layer, task, "ada");
  assert.equal(await renew(layer, late, 60), false);
  assert.equal(await complete(layer, late), false);
  assert.ok(await claim(layer, task, "ada", 60));
});

test("renewing keeps a claim for longer", async (t) => {
  const layer = await connect(t, "renew");
  const task = await addTask(layer, "Write the release notes");
  const ada = await claim(layer, task, "ada", 5);
  assert.ok(ada);
  assert.equal(await renew(layer, ada, 60), true);
  await sleep(5100);
  assert.equal(await claim(layer, task, "bob", 60), undefined);
  assert.equal(await complete(layer, ada), true);
});

test("a completed task stays completed", async (t) => {
  const layer = await connect(t, "completed");
  const task = await addTask(layer, "Find the slow query");
  const ada = await claim(layer, task, "ada", 60);
  assert.ok(ada);
  assert.equal(await complete(layer, ada), true);
  assert.equal(await complete(layer, ada), false);
  assert.equal(await claim(layer, task, "bob", 60), undefined);
  assert.deepEqual(await available(layer), []);
});

test("the agents finish every task, even when one is stopped", async (t) => {
  const url = await start(t, "queue_agents");
  const script = fileURLToPath(new URL("../src/agents.ts", import.meta.url));
  const agents = spawn(execPath, [script, "--url", url, "--pace", "0.2"], {
    stdio: ["pipe", "pipe", "inherit"],
  });
  t.after(() => agents.kill());
  const exited = once(agents, "exit");
  let output = "";
  agents.stdout.on("data", (chunk) => (output += chunk));
  await until(() => /ada claimed/.test(output));
  agents.stdin.write("ada\n");
  assert.deepEqual(await exited, [0, null]);
  assert.match(output, /ada stopped\n/);
  assert.match(output, /(bob|cyd) took over ".*" from ada\n/);
  assert.doesNotMatch(output.split("ada stopped\n")[1] ?? "", /^ada/m);
  const rows = await new Switchboard(url).select(TASKS);
  assert.equal(rows.length, 8);
  assert.ok(rows.every(({ status }) => status === "completed"));
});

test("the guide has the example's SQL", async () => {
  const [guide, schema] = [
    await read("../../../docs/guide/task-queue.md"),
    await read("../schema.sql"),
  ];
  assert.ok(schema.split(";\n\n").every((statement) => guide.includes(statement.trim())));
});
