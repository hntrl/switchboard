import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { readFile, writeFile } from "node:fs/promises";
import { type ServerResponse, createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { env, execPath } from "node:process";
import { json } from "node:stream/consumers";
import { type TestContext, test } from "node:test";
import { fileURLToPath } from "node:url";

import { Switchboard } from "@switchboard/sdk";
import { start, until } from "@switchboard/sdk/testing";

import { QUEUES, type Role, workOnNext } from "../src/agents.ts";
import { Board, setUp } from "../src/board.ts";
import { Project, count } from "../src/project.ts";
import { ScriptedModel } from "../src/scripted.ts";

const never = new AbortController().signal;

async function open(t: TestContext, database: string) {
  const layer = new Switchboard(await start(t, `board_${database}`));
  await setUp(layer);
  const ada = new Board(layer, "ada");
  const project = await Project.copy();
  const run = (name: string, role: Role, lease = 20, signal = never, pace = 0) =>
    workOnNext(
      { board: ada.as(`ada/${name}`), project, owner: "ada", lease },
      role,
      new ScriptedModel(role, pace),
      signal,
    );
  const add = async (role: Role, text: string) => {
    const task = await ada.post(QUEUES[role], text);
    await ada.createTask(task);
    return task;
  };
  const find = async (task: number) =>
    (await ada.view()).tasks.find((found) => found.task === task);
  return { ada, project, run, add, find };
}

function demo(t: TestContext, url: string, args: string[], more: Record<string, string> = {}) {
  const path = fileURLToPath(new URL("../src/demo.ts", import.meta.url));
  const child = spawn(execPath, [path, "--url", url, ...args], {
    env: { ...env, BOARD_USER: "ada", ...more },
  });
  t.after(() => child.kill());
  const found = { child, output: "", exited: once(child, "exit") };
  for (const stream of [child.stdout, child.stderr])
    stream.on("data", (chunk) => (found.output += chunk));
  return found;
}

test("a worker fixes a bug, and a reviewer checks it", async (t) => {
  const { project, run, add, find } = await open(t, "fix");
  const fix = await add("worker", "Fix cart.test.js");
  const review = await add("reviewer", "Review the fix: cart.test.js");
  assert.equal(count(await project.run("cart.test.js")), "1 of 2 tests pass");
  await run("worker-1", "worker");
  await run("reviewer", "reviewer");
  assert.equal((await find(fix))?.note, "2 of 2 tests pass. Changed `src/cart.js`.");
  assert.equal((await find(review))?.note, "2 of 2 tests pass. Approved.");
  assert.equal(count(await project.run("cart.test.js", true)), "1 of 2 tests pass");
});

test("a reviewer turns down a fix that's wrong, or that changes a test", async (t) => {
  const { project, run, add, find } = await open(t, "review");
  await writeFile(`${project.dir}/src/cart.js`, "export const total = () => 0;\n");
  const wrong = await add("reviewer", "Review the fix: cart.test.js");
  await run("reviewer", "reviewer");
  assert.equal((await find(wrong))?.state, "failed");

  const tests = await readFile(`${project.dir}/test/pages.test.js`, "utf8");
  await writeFile(`${project.dir}/test/pages.test.js`, tests.replace(", 3)", ", 2)"));
  assert.equal(count(await project.run("pages.test.js")), "2 of 2 tests pass");
  const cheated = await add("reviewer", "Review the fix: pages.test.js");
  await run("reviewer", "reviewer");
  assert.equal((await find(cheated))?.state, "failed");
});

test("when a worker stops, another one takes its task over", async (t) => {
  const { ada, run, add, find } = await open(t, "stop");
  const task = await add("worker", "Fix cart.test.js");
  const crash = new AbortController();
  const first = run("worker-1", "worker", 2, crash.signal, 0.2);
  await until(async () => (await ada.view()).messages.some(({ thread, id }) => thread < id));
  crash.abort();
  await first.catch(() => {});
  assert.equal((await find(task))?.agent, "ada/worker-1");
  await run("worker-2", "worker", 2);
  const { agent, state } = (await find(task)) ?? {};
  assert.deepEqual([agent, state], ["ada/worker-2", "completed"]);
  const said = (await ada.view()).messages.map(({ text }) => text);
  assert.ok(said.includes("Taking over from worker-1 via ada."));
});

test("the project's code can't write files, use your keys or get away with quitting", async () => {
  const project = await Project.copy();
  const quits = 'import { exit } from "node:process";\nexport const total = 0;\nexit(0);\n';
  await writeFile(`${project.dir}/src/cart.js`, quits);
  assert.equal(count(await project.run("cart.test.js")), "0 of 0 tests pass");
  const snoops = `import { writeFileSync } from "node:fs";
import { env } from "node:process";
import { test } from "node:test";
test(Object.keys(env).join(), () => writeFileSync("found", ""));
`;
  await writeFile(`${project.dir}/test/cart.test.js`, snoops);
  const [result] = await project.run("cart.test.js");
  assert.equal(result?.failed[0]?.name, "PATH");
  assert.match(result?.failed[0]?.error ?? "", /restricted/);
});

test("the demo fixes the shop without a key, and commits once you say so", async (t) => {
  const url = await start(t, "board_demo");
  const { child, exited } = demo(t, url, ["--pace", "0.1"]);
  const layer = new Switchboard(url);
  const ada = new Board(layer, "ada");
  const tasks = async () => (await ada.view()).tasks;
  await until(async () => (await layer.select("SHOW PROJECTIONS")).length > 6);
  const own = await until(async () => {
    const found = (await tasks()).find(({ channel }) => channel === QUEUES.worker);
    return found && ada.post(QUEUES.worker, "Fix initials.test.js");
  });
  await ada.createTask(own);
  const odd = await ada.post(QUEUES.worker, "Add dark mode");
  await ada.createTask(odd);

  const commit = await until(async () => (await tasks()).find(({ state }) => state === "blocked"));
  assert.equal(commit.needs.length, 6);
  await until(async () => (await tasks()).find(({ task }) => task === own)?.state === "completed");
  await until(async () => (await tasks()).find(({ task }) => task === odd)?.state === "failed");
  assert.match((await tasks()).find(({ task }) => task === odd)?.note ?? "", /I'm scripted/);
  await until(async () =>
    (await ada.view()).inbox.some(
      ({ thread, reasons }) => thread === odd && reasons[0] === "mention",
    ),
  );
  await ada.unblock(commit.task);
  await until(async () =>
    (await tasks()).every(({ task, state }) => task === odd || state === "completed"),
  );
  const done = await tasks();
  assert.equal(done.length, 1 + 6 * 2 + 1 + 2);
  assert.match(done.find(({ task }) => task === commit.task)?.note ?? "", /^Committed as \w+\.$/);
  child.kill();
  assert.deepEqual(await exited, [0, null]);
});

/** Answers as OpenAI does, with one tool call after the other. */
async function provider(t: TestContext, answer: (sent: string, response: ServerResponse) => void) {
  const server = createServer(async (request, response) => {
    const sent = JSON.stringify(await json(request));
    response.setHeader("content-type", "application/json");
    answer(sent, response);
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => server.close());
  return {
    OPENAI_API_KEY: "sk-made-up",
    OPENAI_BASE_URL: `http://127.0.0.1:${(server.address() as AddressInfo).port}`,
  };
}

test("with --model, the provider's model does the work", async (t) => {
  const url = await start(t, "board_model");
  const keys = await provider(t, (sent, response) => {
    const [name, input] = sent.includes("an empty cart costs nothing")
      ? ["complete", { result: "Seven tests fail" }]
      : ["run_tests", {}];
    const call = { name, arguments: JSON.stringify(input) };
    const message = {
      role: "assistant",
      content: null,
      tool_calls: [{ id: `call_${name}`, type: "function", function: call }],
    };
    const choices = [{ index: 0, finish_reason: "tool_calls", message }];
    response.end(JSON.stringify({ id: name, object: "chat.completion", model: "fake", choices }));
  });
  const found = demo(t, url, ["--model", "openai:gpt-4.1"], keys);
  await until(() => found.output.includes("lead claimed"));
  const ada = new Board(new Switchboard(url), "ada");
  const goal = await until(async () =>
    (await ada.view()).tasks.find(({ state }) => state === "completed"),
  );
  assert.equal(goal.note, "Seven tests fail");
  assert.match(found.output, /run on `openai:gpt-4.1`/);
  assert.doesNotMatch(found.output, /scripted|sk-made-up/);
});

test("a key that's refused stops the demo, and isn't shown", async (t) => {
  const url = await start(t, "board_key");
  const keys = await provider(t, (_, response) => {
    response.statusCode = 401;
    response.end(JSON.stringify({ error: { message: "Incorrect API key provided: sk-made-up" } }));
  });
  const found = demo(t, url, ["--model", "openai:gpt-4.1"], keys);
  assert.deepEqual(await found.exited, [1, null]);
  assert.match(found.output, /doesn't accept your API key/);
  assert.doesNotMatch(found.output, /sk-made-up/);
});
