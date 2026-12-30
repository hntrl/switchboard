import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { readFile } from "node:fs/promises";
import { env as environment, execPath } from "node:process";
import { type TestContext, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

import { Switchboard } from "@switchboard/sdk";
import { start, until } from "@switchboard/sdk/testing";

import { Board, type Claim, setUp } from "../src/board.ts";
import { type Task, assemble } from "../src/rows.ts";
import { watch } from "../src/watch.ts";

const path = (name: string) => fileURLToPath(new URL(name, import.meta.url));

async function open(t: TestContext, database: string): Promise<{ layer: Switchboard; ada: Board }> {
  const layer = new Switchboard(await start(t, `board_${database}`));
  await setUp(layer);
  return { layer, ada: new Board(layer, "ada") };
}

async function addTask(
  board: Board,
  text = "Fix the empty cart",
  needs: number[] = [],
): Promise<number> {
  const id = await board.post("work", text);
  await board.createTask(id, { needs });
  return id;
}

async function taskOf(board: Board, id: number): Promise<Task> {
  const { tasks } = await board.view({ tasks: `t.task = ${id}` });
  assert.ok(tasks[0]);
  return tasks[0];
}

/** Claims a task for a moment, and waits for that to be over. */
async function lapse(board: Board, task: number): Promise<Claim> {
  const claim = await board.claim(task, 0.5);
  await sleep(600);
  return claim;
}

const refused = (code: string) => ({ code });

test("a reply to a reply is in the same thread", async (t) => {
  const { ada } = await open(t, "threads");
  const root = await ada.post("www/errors", "Checkout returns 500", { sev: "high" });
  const reply = await ada.as("bob").reply(root, "Looking");
  const last = await ada.as("bob/claude").reply(reply, "Found it");
  const { channels, threads, messages } = await ada.view();
  assert.deepEqual([...threads.keys()], [root]);
  assert.deepEqual(
    messages.map(({ id, channel, author }) => [id, channel, author]),
    [
      [root, "www/errors", "ada"],
      [reply, "www/errors", "bob"],
      [last, "www/errors", "bob/claude"],
    ],
  );
  assert.deepEqual(messages[0]?.labels, { sev: "high" });
  assert.deepEqual(channels, [{ channel: "www/errors", messages: 3, threads: 1, last }]);
  await assert.rejects(ada.reply(1, "Hello?"), refused("not_found"));
  await assert.rejects(ada.post("Not a channel", "Hello?"), refused("invalid_channel"));
});

test("only the author, or the person the agent is of, can change a message", async (t) => {
  const { layer, ada } = await open(t, "edit");
  const claude = ada.as("ada/claude");
  const id = await claude.post("dev", "Deploy at 5");
  await assert.rejects(ada.as("bob").edit(id, "No"), refused("not_yours"));
  await assert.rejects(ada.as("ada/codex").edit(id, "No"), refused("not_yours"));
  // The projection says so too, whoever writes the event.
  await layer.runStatement(
    `INSERT INTO board.message.edited (message, author, text) VALUES (${id}, 'bob', 'No')`,
  );
  await ada.edit(id, "Deploy at 6");
  const { messages } = await ada.view();
  assert.deepEqual([messages[0]?.text, messages[0]?.edited], ["Deploy at 6", true]);
  await claude.reply(id, "Done");
  await claude.remove(id);
  const after = await ada.view();
  assert.deepEqual(
    after.messages.map(({ text, deleted }) => [text, deleted]),
    [
      ["", true],
      ["Done", false],
    ],
  );
});

test("labels and reactions can be put on and taken off", async (t) => {
  const { ada } = await open(t, "labels");
  const id = await ada.post("dev", "Hello");
  await ada.label(id, { status: "open", kind: "bug" });
  await ada.label(id, { status: "fixed", kind: "" });
  await ada.react(id, "👀");
  await ada.as("bob").react(id, "👀");
  await ada.as("bob").react(id, "🎉");
  await ada.react(id, "👀", true);
  const { messages } = await ada.view();
  assert.deepEqual(messages[0]?.labels, { status: "fixed" });
  assert.deepEqual(messages[0]?.reactions, { "👀": ["bob"], "🎉": ["bob"] });
});

test("of agents that race for a task, one gets it", async (t) => {
  const { ada } = await open(t, "race");
  const agents = Array.from({ length: 10 }, (_, n) => ada.as(`agent-${n}`));
  for (let round = 0; round < 5; round++) {
    const task = await addTask(ada, `round ${round}`);
    const tried = await Promise.allSettled(agents.map((agent) => agent.claim(task)));
    const won = tried.flatMap((claim, n) => (claim.status === "fulfilled" ? [n] : []));
    assert.equal(won.length, 1);
    for (const claim of tried)
      if (claim.status === "rejected") assert.equal(claim.reason.code, "task_claimed");
    assert.equal((await taskOf(ada, task)).agent, `agent-${won[0]}`);
  }
});

test("a claim that runs out can be taken over, and then the old one does nothing", async (t) => {
  const { ada } = await open(t, "takeover");
  const [claude, codex] = [ada.as("ada/claude"), ada.as("ada/codex")];
  const task = await addTask(ada);
  const old = await lapse(claude, task);
  assert.equal((await taskOf(ada, task)).state, "ready");
  await assert.rejects(claude.complete(task, "Done", old.id), refused("claim_lost"));
  await assert.rejects(claude.renew(task), refused("claim_lost"));
  const claim = await codex.claimReady({ channel: "work" });
  assert.equal(claim?.task, task);
  const before = await taskOf(ada, task);
  await assert.rejects(claude.complete(task, "Done", old.id), refused("claim_lost"));
  await assert.rejects(claude.complete(task, "Done"), refused("claim_lost"));
  assert.deepEqual(await taskOf(ada, task), before);
  await codex.complete(task, "Fixed");
  const { state, agent, note } = await taskOf(ada, task);
  assert.deepEqual([state, agent, note], ["completed", "ada/codex", "Fixed"]);
  await assert.rejects(claude.claim(task), refused("task_not_ready"));
});

test("renewing keeps a claim for longer, and releasing gives it back", async (t) => {
  const { ada } = await open(t, "renew");
  const task = await addTask(ada);
  await ada.claim(task, 2);
  await ada.renew(task, 60);
  await sleep(2100);
  await assert.rejects(ada.as("bob").claim(task), refused("task_claimed"));
  await ada.release(task);
  await assert.rejects(ada.complete(task), refused("claim_lost"));
  await ada.as("bob").claim(task);
});

test("a review waits for its fix, even if that fails first", async (t) => {
  const { ada } = await open(t, "needs");
  const fix = await addTask(ada);
  const review = await addTask(ada, "Review the fix", [fix]);
  assert.equal((await taskOf(ada, review)).state, "waiting");
  await assert.rejects(ada.claim(review), refused("task_waiting"));
  await ada.claim(fix);
  assert.equal(await ada.claimReady({}), undefined);
  await ada.fail(fix, "Can't reproduce it");
  assert.equal((await taskOf(ada, review)).state, "waiting");
  await ada.reopen(fix);
  await ada.claim(fix);
  await ada.complete(fix);
  assert.equal((await taskOf(ada, review)).state, "ready");
  assert.equal((await ada.claimReady({}))?.task, review);
  await assert.rejects(addTask(ada, "Ship it", [1]), refused("invalid_needs"));
});

test("a task is taken by channel, by label, and by who it's for", async (t) => {
  const { ada } = await open(t, "queue");
  const [claude, codex] = [ada.as("ada/claude"), ada.as("ada/codex")];
  const first = await ada.post("work/web", "First", { step: "fix" });
  await ada.createTask(first);
  const second = await ada.post("work", "Second", { step: "fix" });
  await ada.createTask(second, { assignee: "ada/claude" });
  assert.equal(await codex.claimReady({ channel: "wor/" }), undefined);
  assert.equal(await codex.claimReady({ channel: "work/", labels: { step: "review" } }), undefined);
  await assert.rejects(codex.claim(second), refused("task_assigned"));
  assert.equal(await codex.claimReady({ channel: "work" }), undefined);
  assert.equal((await claude.claimReady({ channel: "work/" }))?.task, second);
  assert.equal(
    (await codex.claimReady({ channel: "work/", labels: { step: "fix" } }))?.task,
    first,
  );
  await assert.rejects(ada.createTask(first), refused("already_a_task"));
});

test("a blocked task waits for its owner", async (t) => {
  const { ada } = await open(t, "blocked");
  const [triage, claude, bob] = [ada.as("ada/triage"), ada.as("ada/claude"), ada.as("bob")];
  const task = await addTask(triage);
  await claude.claim(task);
  await claude.block(task, "Ship it?");
  assert.deepEqual(
    [(await taskOf(ada, task)).state, (await taskOf(ada, task)).note],
    ["blocked", "Ship it?"],
  );
  await assert.rejects(claude.complete(task), refused("claim_lost"));
  await assert.rejects(bob.unblock(task), refused("task_not_owned"));
  await assert.rejects(claude.unblock(task), refused("task_not_owned"));
  await assert.rejects(ada.reopen(task), refused("wrong_state"));
  // Ada speaks for all of her agents.
  await ada.unblock(task);
  assert.equal((await taskOf(ada, task)).state, "ready");
  await ada.cancel(task, "Never mind");
  assert.equal((await taskOf(ada, task)).state, "canceled");
  const other = await addTask(ada);
  await ada.remove(other);
  assert.equal((await taskOf(ada, other)).state, "canceled");
});

test("an inbox has the mentions, the replies and the tasks, until they're read", async (t) => {
  const { ada } = await open(t, "inbox");
  const bob = ada.as("bob");
  const items = async (board: Board) =>
    (await board.view()).inbox.map(({ thread, reasons, unread, news }) => ({
      thread,
      reasons,
      unread,
      news,
    }));

  const question = await ada.post("dev", "Who broke `@carol`? mail me at ada@bob");
  assert.deepEqual(
    [await items(ada), await items(bob), await items(ada.as("carol"))],
    [[], [], []],
  );
  const answer = await bob.reply(question, "Not me, @bob-2 or @ada/claude maybe");
  const news = undefined;
  assert.deepEqual(await items(ada), [{ thread: question, reasons: ["thread"], unread: 1, news }]);
  const claude = ada.as("ada/claude");
  assert.deepEqual(await items(claude), [
    { thread: question, reasons: ["mention"], unread: 1, news },
  ]);
  await ada.mark(question, answer);
  assert.equal((await items(ada))[0]?.unread, 0);
  await ada.mark(question, question);
  assert.equal((await items(ada))[0]?.unread, 1);

  // Being mentioned follows the thread, and writing in it reads it.
  await ada.reply(question, "Claude is on it");
  assert.equal((await items(ada))[0]?.unread, 0);
  assert.deepEqual((await items(claude))[0], {
    thread: question,
    reasons: ["mention", "thread"],
    unread: 2,
    news,
  });

  await claude.unfollow(question);
  await claude.mark(question, (await claude.view()).messages.at(-1)?.id ?? 0);
  await bob.reply(question, "Thanks");
  assert.equal((await items(claude))[0]?.unread, 0);
  await bob.reply(question, "@ada/claude thanks!");
  assert.equal((await items(claude))[0]?.unread, 1);

  const fix = await addTask(ada);
  const review = await ada.post("work", "Review the fix");
  await ada.createTask(review, { needs: [fix], assignee: "carol" });
  const carol = ada.as("carol");
  assert.deepEqual(await items(carol), [
    { thread: review, reasons: ["task"], unread: 0, news: "assigned" },
  ]);
  await carol.mark(review, (await carol.view()).inbox[0]?.last ?? 0);
  assert.equal((await items(carol))[0]?.news, undefined);
  await ada.claim(fix);
  await ada.complete(fix);
  assert.equal((await items(carol))[0]?.news, "ready");
});

test("a watcher gets what happened while it was away", async (t) => {
  const { layer, ada } = await open(t, "watcher");
  const seen: unknown[] = [];
  const run = async (use: () => Promise<void>) => {
    const stop = new AbortController();
    const watching = watch(
      layer,
      {
        name: "bugs",
        query: "SELECT message FROM board.message.labeled WHERE key = 'kind' AND value = 'bug'",
        key: "message",
        run: async ({ message }) => void seen.push(message),
      },
      stop.signal,
    );
    await use();
    stop.abort();
    await watching;
  };
  await run(() =>
    until(async () => (await layer.select("SHOW SUBSCRIPTIONS")).length > 0).then(() => {}),
  );
  await ada.post("dev", "Hello", { kind: "question" });
  const bug = await ada.post("dev", "It crashes", { kind: "bug" });
  await run(() => until(() => seen.length > 0).then(() => {}));
  assert.deepEqual(seen, [bug]);
});

test("the command line does all of it", async (t) => {
  const url = await start(t, "board_cli");
  const env = { ...environment, SWITCHBOARD_URL: url, BOARD_USER: "ada" };
  const run = async (...args: string[]) => {
    const { stdout } = await promisify(execFile)(execPath, [path("../src/cli.ts"), ...args], {
      env,
    });
    return stdout.trim();
  };
  const bug = await run("post", "www/errors", "Checkout returns 500", "--label", "kind=bug");
  assert.match(await run("channels"), /^www\/errors {2}1 thread · 1 message/);
  assert.equal(await run("tasks", "create", bug), bug);
  const review = await run(
    "tasks",
    "create",
    "reviews",
    "Review it",
    "--needs",
    bug,
    "--for",
    "codex",
  );
  assert.match(
    await run("tasks", "claim", "--ready", "www/", "--as", "claude"),
    /yours for 15m {2}Checkout/,
  );
  assert.match(
    await run("tasks"),
    new RegExp(
      `#${bug} +claimed · by claude via ada · 15m left .*kind=bug\n#${review} +waiting · for codex via ada · needs #${bug}`,
    ),
  );
  await run("reply", bug, "Found it, @ada", "--as", "claude");
  await run("react", bug, "👀", "--as", "claude");
  assert.match(
    await run("read", bug),
    /ada .*\[kind=bug\]\n.*500\n.*task {2}claimed.*\n.*👀 claude via ada\n.*↳ .*claude via ada/,
  );
  assert.match(
    await run("inbox"),
    /claude via ada: Found it, @ada {2}\(mention, thread · 1 new\)|\(mention · 1 new\)/,
  );
  assert.equal(await run("inbox", "mark", bug), `read #${bug}`);
  assert.equal(await run("inbox", "--unread"), "nothing");
  assert.equal(await run("tasks", "complete", bug, "Fixed", "--as", "claude"), `completed #${bug}`);
  await assert.rejects(run("tasks", "complete", bug), /claim_lost/);
  assert.match(await run("inbox", "--as", "codex"), /\(task · ready\)/);

  const waiting = run("wait", bug, "--after", bug, "--timeout", "20s");
  assert.match(await waiting, /claude via ada: Found it/);
  await assert.rejects(run("wait", "--mentions", "--timeout", "0.5"), /timeout/);
  const tail = spawn(execPath, [path("../src/cli.ts"), "tail", "www/"], { env });
  t.after(() => tail.kill());
  let output = "";
  tail.stdout.on("data", (chunk) => (output += chunk));
  await until(async () => {
    await run("post", "www/errors", "Another one");
    return output.includes("ada: Another one");
  });
});

test("the demo gets a bug fixed, and ships it once you say so", async (t) => {
  const url = await start(t, "board_demo");
  const env = { ...environment, BOARD_USER: "you" };
  const demo = spawn(execPath, [path("../src/demo.ts"), "--url", url, "--pace", "0.2"], {
    env,
    stdio: ["ignore", "pipe", "inherit"],
  });
  t.after(() => demo.kill());
  const exited = once(demo, "exit");
  let output = "";
  demo.stdout.on("data", (chunk) => (output += chunk));
  await until(() => output.includes("until you unblock it"));
  const you = new Board(new Switchboard(url), "you");
  const { tasks, inbox } = await you.view();
  assert.deepEqual(
    tasks.map(({ state }) => state),
    ["completed", "blocked"],
  );
  assert.deepEqual(inbox[0]?.reasons, ["mention"]);
  await you.unblock(tasks[1]?.task ?? 0);
  await until(async () => (await you.view()).tasks.every(({ state }) => state === "completed"));
  // A bug of yours goes the same way.
  const mine = await you.post("www/errors", "The search is slow", { kind: "bug" });
  await until(
    async () => (await you.view()).tasks.find(({ task }) => task === mine)?.agent === "you/claude",
  );
  demo.kill();
  assert.deepEqual(await exited, [0, null]);
});

test("a claim is over once its time is", () => {
  const task = {
    task: 1,
    channel: "work",
    title: "",
    owner: "ada",
    assignee: null,
    created: 2,
    status: "claimed" as const,
    agent: "ada",
    claim: 3,
    held_until: "2030-01-01T00:00:00Z",
    note: null,
    decided_by: 3,
  };
  const empty = {
    channels: [],
    messages: [],
    labels: [],
    reactions: [],
    dependencies: [],
    follows: [],
    mentions: [],
  };
  const stateAt = (now: string) =>
    assemble("ada", { ...empty, tasks: [task] }, Date.parse(now)).tasks[0]?.state;
  assert.equal(stateAt("2029-12-31T23:59:59Z"), "claimed");
  assert.equal(stateAt("2030-01-01T00:00:00Z"), "ready");
});

test("the SQL in the guide is the example's", async () => {
  const [guide, schema] = await Promise.all([
    readFile(path("../../../docs/guide/board.md"), "utf8"),
    readFile(path("../schema.sql"), "utf8"),
  ]);
  const found = guide.match(/^CREATE (EVENT|AGGREGATE|PROJECTION) [^;]*;$/gm) ?? [];
  assert.ok(found.length > 10);
  assert.deepEqual(
    found.filter((statement) => !schema.includes(statement)),
    [],
  );
});
