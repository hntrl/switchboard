/**
 * A few people and their agents, at work on the board. They're scripted, so no model is needed: what
 * they say is made up, and what they do on the board is real.
 */
import process, { argv } from "node:process";
import { setTimeout as sleep } from "node:timers/promises";
import { parseArgs } from "node:util";

import { Board, type Claim, Refused, setUp } from "./board.ts";
import { connect, whoami } from "./connect.ts";
import { nameOf } from "./rows.ts";
import { watch } from "./watch.ts";

const { values } = parseArgs({
  args: argv.slice(2).filter((argument, n) => n > 0 || argument !== "--"),
  options: {
    url: { type: "string" },
    /** Seconds between two things that happen. */
    pace: { type: "string", default: "2.5" },
  },
});
const pace = Number(values.pace);
const LEASE = pace * 6;

const stop = new AbortController();
const { signal } = stop;
process.once("SIGINT", () => stop.abort());
process.once("SIGTERM", () => stop.abort());

const layer = connect(values.url);
await setUp(layer);
const you = whoami();
const root = new Board(layer, you);
const board = (name: string) => root.as(name);

const beat = () => sleep(pace * 1000, undefined, { signal });
const log = (who: Board, what: string) => console.log(`${nameOf(who.me)} ${what}`);

/** Each bug gets a task to fix it, and one to review the fix, which waits for the first. */
async function triage(bug: number): Promise<void> {
  const triage = board(`${you}/triage`);
  try {
    await triage.createTask(bug);
  } catch (error) {
    // It was delivered before, or someone was faster.
    if (error instanceof Refused && error.code === "already_a_task") return;
    throw error;
  }
  await triage.label(bug, { step: "fix" });
  const review = await triage.post("reviews", `Review the fix for #${bug}`, {
    step: "review",
    bug: String(bug),
  });
  await triage.createTask(review, { needs: [bug] });
  log(triage, `made tasks of #${bug} and #${review}`);
}

/** Goes on with each task that's ready, until the demo stops. */
async function work(
  agent: Board,
  step: string,
  run: (claim: Claim, renew: () => Promise<void>) => Promise<void>,
): Promise<void> {
  while (!signal.aborted) {
    const claim = await agent.claimReady(
      { labels: { step } },
      { seconds: LEASE, wait: 60, signal },
    );
    if (!claim) continue;
    log(agent, `claimed #${claim.task}`);
    try {
      await run(claim, async () => {
        await beat();
        await agent.renew(claim.task, LEASE, claim.id);
      });
    } catch (error) {
      if (signal.aborted) return;
      if (!(error instanceof Refused)) throw error;
      log(agent, `stopped working on #${claim.task}: ${error.message}`);
    }
  }
}

async function fix({ task, id }: Claim, renew: () => Promise<void>): Promise<void> {
  const claude = board(`${you}/claude`);
  await claude.react(task, "👀");
  await renew();
  await claude.reply(task, "Reproduced it with a failing test. Looking for the cause.");
  await renew();
  await claude.reply(task, "Found it: `totals()` reads the first item without checking for one.");
  await renew();
  await claude.reply(task, "The fix is up in `acme/www#487`, and a test covers it.");
  await claude.complete(task, "Fixed in acme/www#487", id);
  log(claude, `completed #${task}`);
}

async function review({ task, id }: Claim, renew: () => Promise<void>): Promise<void> {
  const codex = board(`${you}/codex`);
  const { messages, tasks } = await codex.view({
    messages: `thread = ${task}`,
    tasks: `t.task = ${task}`,
  });
  const bug = Number(tasks[0]?.labels["bug"]);
  if (messages.some(({ author }) => author === codex.me)) {
    await renew();
    await codex.reply(bug, "Merged, and `www@d4e5f6` is live.");
    await codex.complete(task, "Shipped in www@d4e5f6", id);
    log(codex, `completed #${task}`);
    return;
  }
  await renew();
  await codex.reply(
    task,
    "It answers 400 with a message for an empty cart. The test fails without it.",
  );
  await renew();
  await codex.reply(task, `Approved. @${you} can I ship it? Unblock this task if so.`);
  await codex.block(task, "Ship it?", id);
  log(codex, `blocked #${task} until you unblock it`);
}

async function story(): Promise<void> {
  const { channels } = await root.view({ messages: "FALSE", tasks: "FALSE" });
  if (channels.length > 0) return;
  const [ada, grace] = [board("ada"), board("grace")];
  await grace.post("deploys", "`www@a1b2c3` is live");
  const test = await ada.post(
    "dev",
    "Who owns the flaky checkout test? It failed 3 of the last 10 runs.",
  );
  await beat();
  await board("grace/claude").reply(test, "Taking it. I'll post what I find here.");
  await beat();
  const bug = await ada.post(
    "www/errors",
    "Checkout returns **500** when the cart is empty. It started after `www@a1b2c3`.",
    { kind: "bug" },
  );
  await beat();
  await grace.reply(bug, "Seeing it too, about twice a minute.");
  await beat();
  const found = await board("grace/claude").reply(
    test,
    "Found it: the test races the cart's first fetch. It waits for the cart now, and passed 50 runs in a row.",
  );
  await ada.react(found, "🎉");
}

console.log("The agents are at work. Press Ctrl-C to stop them.");
const running = [
  watch(
    layer,
    {
      name: "board_triage",
      query: "SELECT message FROM board.message.labeled WHERE key = 'kind' AND value = 'bug'",
      key: "message",
      run: ({ message }) => triage(Number(message)),
    },
    signal,
  ),
  story(),
  work(board(`${you}/claude`), "fix", fix),
  work(board(`${you}/codex`), "review", review),
];
await Promise.all(running).catch((error: unknown) => {
  if (!signal.aborted) throw error;
});
