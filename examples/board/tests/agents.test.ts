import { BaseChatModel } from "@langchain/core/language_models/chat_models";
import { AIMessage, type BaseMessage } from "@langchain/core/messages";
import { Switchboard } from "@switchboard/sdk";
import { start, until } from "@switchboard/sdk/testing";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { readFile, writeFile } from "node:fs/promises";
import { type ServerResponse, createServer } from "node:http";
import { type AddressInfo } from "node:net";
import { env, execPath } from "node:process";
import { json } from "node:stream/consumers";
import { type TestContext, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";

import { QUEUES, type Role, workOnNext } from "../src/agents.ts";
import { answering } from "../src/answers.ts";
import { Board, setUp } from "../src/board.ts";
import { Project, count } from "../src/project.ts";
import { ScriptedModel } from "../src/scripted.ts";
import { watch } from "../src/watch.ts";

const never = new AbortController().signal;

async function open(t: TestContext, database: string) {
  const layer = new Switchboard(await start(t, `board_${database}`));
  await setUp(layer);
  const ada = new Board(layer, "ada");
  const project = await Project.copy();
  const work = (name: string, role: Role, model: BaseChatModel, lease = 20, signal = never) =>
    workOnNext({ board: ada.as(`ada/${name}`), project, owner: "ada", lease }, role, model, signal);
  const run = (name: string, role: Role, lease = 20, signal = never, pace = 0) =>
    work(name, role, new ScriptedModel(role, pace), lease, signal);
  const add = async (role: Role, text: string) => {
    const task = await ada.post(QUEUES[role], text);
    await ada.createTask(task);
    return task;
  };
  const find = async (task: number) =>
    (await ada.view()).tasks.find((found) => found.task === task);
  const thread = async (id: number) =>
    ((await ada.view()).threads.get(id) ?? []).map(({ author, text }) => [author, text]);
  return { layer, ada, project, work, run, add, find, thread };
}

/** Does what it's told, one step a turn, and keeps what it was sent. After that it only talks. */
class Fake extends BaseChatModel {
  readonly sent: string[] = [];
  readonly #steps: [tool: string, args: Record<string, unknown>][];
  readonly #says: string;

  constructor(steps: [tool: string, args: Record<string, unknown>][], says = "Done.") {
    super({});
    this.#steps = steps;
    this.#says = says;
  }

  _llmType(): string {
    return "fake";
  }

  override bindTools(): this {
    return this;
  }

  async _generate(messages: BaseMessage[]) {
    this.sent.push(messages.map(({ text }) => text).join("\n"));
    const step = this.#steps.shift();
    const calls = step ? [{ name: step[0], args: step[1], id: `call-${this.sent.length}` }] : [];
    const message = new AIMessage({ content: step ? "" : this.#says, tool_calls: calls });
    return { generations: [{ text: message.text, message }] };
  }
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
  assert.equal((await find(wrong))?.state, "blocked");

  const tests = await readFile(`${project.dir}/test/pages.test.js`, "utf8");
  await writeFile(`${project.dir}/test/pages.test.js`, tests.replace(", 3)", ", 2)"));
  assert.equal(count(await project.run("pages.test.js")), "2 of 2 tests pass");
  const cheated = await add("reviewer", "Review the fix: pages.test.js");
  await run("reviewer", "reviewer");
  assert.equal((await find(cheated))?.state, "blocked");
});

test("to unblock the commit is a yes, also after a claim ran out and while a test fails", async (t) => {
  const { ada, project, work, run, add, find, thread } = await open(t, "unblock");
  await add("worker", "Fix cart.test.js");
  await run("worker-1", "worker");
  await writeFile(`${project.dir}/src/slug.js`, "export const slug = () => 'halfway';\n");
  const task = await add("lead", "Commit the fixes, once they're reviewed");
  // It would go on talking after it has asked.
  const asks = new Fake([
    ["commit", { message: "Fix the cart" }],
    ["reply", { text: "This task isn't mine anymore." }],
  ]);
  await work("lead", "lead", asks);
  assert.equal(asks.sent.length, 1);
  const { state, note } = (await find(task)) ?? {};
  assert.equal(state, "blocked");
  assert.match(note ?? "", /`slug.test.js`.* still fails. Shall I commit the rest\?/);
  assert.match(note ?? "", /create the task `Fix slug.test.js`/);
  assert.deepEqual(await thread(task).then((all) => all.at(-1)), ["ada/lead", `@ada ${note}`]);

  await ada.unblock(task);
  assert.deepEqual((await thread(task)).at(-1), ["ada", "Yes, go ahead."]);
  const lapsed = await ada.as("ada/lead").claim(task, 1);
  await ada.as("ada/lead").reply(task, "This task isn't mine anymore.");
  assert.equal(lapsed.task, task);

  const commits = new Fake([["commit", { message: "Fix the cart" }]]);
  await work("lead", "lead", commits);
  assert.equal(commits.sent.length, 1);
  assert.match(commits.sent[0] ?? "", /ada: Yes, go ahead\./);
  assert.match(
    commits.sent[0] ?? "",
    /You have this task now\..*out of date\.\s+ada unblocked it, and that's a yes/,
  );
  const done = await find(task);
  assert.equal(done?.state, "completed");
  assert.match(done?.note ?? "", /^Committed as \w+\. .*slug.test.js` still fails/);
  // Only what passes is in it.
  assert.equal(await project.changes("cart.test.js"), "");
  assert.match(await project.changes("slug.test.js"), /halfway/);
});

test("an agent that won't or can't do a task leaves it blocked, with its question", async (t) => {
  const { work, add, find, thread } = await open(t, "decline");
  const task = await add("worker", "Add dark mode");
  await work("worker-1", "worker", new Fake([], "Which colors do you want?"));
  const { state, note } = (await find(task)) ?? {};
  assert.deepEqual([state, note], ["blocked", "Which colors do you want?"]);
  assert.deepEqual((await thread(task)).at(-1), ["ada/worker-1", "@ada Which colors do you want?"]);
});

test("what a person writes gets one answer, from the agent that it's for", async (t) => {
  const { layer, ada, add, thread } = await open(t, "answers");
  const project = await Project.copy();
  const model = new Fake([], "Seven tests fail.");
  const roles = new Map<string, Role>([
    ["lead", "lead"],
    ["worker-1", "worker"],
  ]);
  const stop = new AbortController();
  const desk = { board: ada, project, owner: "ada", agents: () => roles, model };
  const watching = watch(layer, answering(desk), stop.signal);
  await until(async () => (await layer.select("SHOW SUBSCRIPTIONS")).length > 0);

  const task = await add("worker", "Fix cart.test.js");
  await ada.as("ada/worker-1").claim(task);
  await ada.reply(task, "What's the cause?");
  const question = await ada.post("shop/plan", "How are the tests?");
  const elsewhere = await ada.post("dev", "Nothing for you");
  const mention = await ada.post("dev", "@worker-1 are you there?");
  const people = await ada.post("shop/plan", "@grace what do you think?");
  const answered = async (id: number) => (await thread(id)).filter(([author]) => author !== "ada");
  for (const id of [task, question, mention])
    await until(async () => (await answered(id)).length > 0);
  // Long enough for an answer to an answer.
  await sleep(3000);
  assert.deepEqual(await answered(task), [["ada/worker-1", "Seven tests fail."]]);
  assert.deepEqual(await answered(question), [["ada/lead", "Seven tests fail."]]);
  assert.deepEqual(await answered(mention), [["ada/worker-1", "Seven tests fail."]]);
  assert.deepEqual([await answered(elsewhere), await answered(people)], [[], []]);
  assert.equal(model.sent.length, 3);
  assert.ok(model.sent.some((sent) => /ada: What's the cause\?/.test(sent)));

  // To unblock a task isn't to ask something.
  await ada.as("ada/worker-1").block(task, "Shall I?");
  await ada.unblock(task);
  await sleep(3000);
  assert.equal((await answered(task)).length, 1);
  stop.abort();
  await watching;
});

test("the lead makes a task of what it's asked for, and has it committed", async (t) => {
  const { layer, ada } = await open(t, "asked");
  const project = await Project.copy();
  const model = new Fake(
    [
      ["write_file", { file_path: "/src/new.js", content: "" }],
      ["create_task", { test: "initials.test.js", text: "Fix initials.test.js" }],
    ],
    "It's a task now.",
  );
  const agents = () => new Map<string, Role>([["lead", "lead"]]);
  const stop = new AbortController();
  const desk = { board: ada, project, owner: "ada", agents, model };
  const watching = watch(layer, answering(desk), stop.signal);
  await until(async () => (await layer.select("SHOW SUBSCRIPTIONS")).length > 0);
  const asked = await ada.post("shop/plan", "Please fix the initials");
  await until(async () => (await ada.view()).threads.get(asked)?.length === 2);
  const tasks = (await ada.view()).tasks.map(({ channel, state }) => [channel, state]);
  assert.deepEqual(tasks, [
    ["shop/bugs", "ready"],
    ["shop/reviews", "waiting"],
    ["shop/plan", "waiting"],
  ]);
  await assert.rejects(readFile(`${project.dir}/src/new.js`));
  stop.abort();
  await watching;
});

test("when a worker stops, another one takes its task over", async (t) => {
  const { ada, run, add, find } = await open(t, "stop");
  const task = await add("worker", "Fix cart.test.js");
  const crash = new AbortController();
  const first = run("worker-1", "worker", 2, crash.signal, 0.2);
  await until(async () => (await find(task))?.state === "claimed");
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
  const running = "SELECT name FROM system.projections WHERE status = 'running'";
  await until(async () => (await layer.select(running)).length > 6);
  // As soon as there's a channel to write in.
  const asked = await until(async () => {
    const [found] = (await ada.view()).channels;
    return found && ada.post(QUEUES.lead, "Hello?");
  });
  const own = await until(async () => {
    const found = (await tasks()).find(({ channel }) => channel === QUEUES.worker);
    return found && ada.post(QUEUES.worker, "Fix initials.test.js");
  });
  await ada.createTask(own);
  const odd = await ada.post(QUEUES.worker, "Add dark mode");
  await ada.createTask(odd);

  const commit = await until(async () =>
    (await tasks()).find(({ state, channel }) => state === "blocked" && channel === QUEUES.lead),
  );
  assert.equal(commit.needs.length, 6);
  await until(async () => (await tasks()).find(({ task }) => task === own)?.state === "completed");
  await until(async () => (await tasks()).find(({ task }) => task === odd)?.state === "blocked");
  assert.match((await tasks()).find(({ task }) => task === odd)?.note ?? "", /I'm scripted/);
  await until(async () =>
    (await ada.view()).inbox.some(
      ({ thread, reasons }) => thread === odd && reasons[0] === "mention",
    ),
  );
  const answer = await until(async () => (await ada.view()).threads.get(asked)?.[1]);
  assert.match(answer.text, /^I'm scripted/);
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
