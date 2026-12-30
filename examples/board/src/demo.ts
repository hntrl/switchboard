/**
 * Agents that share out the bugs of a small project through the board, and fix them in a copy of it.
 * Without `--model` their model is a script, so no key is needed.
 */
import process, { argv, stdin } from "node:process";
import { createInterface } from "node:readline";
import { parseArgs } from "node:util";

import { initChatModel } from "langchain";

import { QUEUES, type Role, workOnNext } from "./agents.ts";
import { Board, Refused, setUp } from "./board.ts";
import { connect, whoami } from "./connect.ts";
import { Project } from "./project.ts";
import { nameOf } from "./rows.ts";
import { ScriptedModel } from "./scripted.ts";
import { watch } from "./watch.ts";

const { values } = parseArgs({
  args: argv.slice(2).filter((argument, n) => n > 0 || argument !== "--"),
  options: {
    url: { type: "string" },
    /** A real one, such as anthropic:claude-sonnet-5-5. */
    model: { type: "string" },
    /** How many seconds the scripted model thinks for. */
    pace: { type: "string", default: "2.5" },
  },
});

/** Seconds that a claim lasts. It's how long a task waits when its agent stops. */
const LEASE = 20;

const AGENTS: Record<string, Role> = {
  lead: "lead",
  "worker-1": "worker",
  "worker-2": "worker",
  reviewer: "reviewer",
};
const GOAL = `Get the shop's tests to pass${values.model ? "" : " (scripted agents)"}

Leave \`initials.test.js\`. That one is for whoever reads this to hand out.`;
const SCRIPTED = `These agents are scripted, and their fixes were written beforehand. \
They do change the files, run the tests and use the board.`;

const stop = new AbortController();
process.once("SIGINT", () => stop.abort());
process.once("SIGTERM", () => stop.abort());

const real = values.model ? await initChatModel(values.model) : undefined;
const layer = connect(values.url);
await setUp(layer);
const you = whoami();
const root = new Board(layer, you);
const project = await Project.copy();

interface Running {
  own: AbortController;
  task?: number | undefined;
}
/** The agents that are at work: what stops each of them, and the task it has. */
const running = new Map<string, Running>();

async function start(name: string, role: Role): Promise<void> {
  const own = new AbortController();
  const now: Running = { own };
  running.set(name, now);
  const signal = AbortSignal.any([stop.signal, own.signal]);
  const shop = { board: root.as(`${you}/${name}`), project, owner: you, lease: LEASE };
  const model = real ?? new ScriptedModel(role, Number(values.pace));
  while (!signal.aborted) {
    try {
      await workOnNext(shop, role, model, signal, (claimed) => {
        now.task = claimed;
        console.log(`${name} claimed #${claimed}`);
      });
    } catch (error) {
      if (signal.aborted) break;
      if (!(error instanceof Refused)) throw error;
      console.log(`${name} lost #${now.task}: ${error.message}`);
    }
    now.task = undefined;
  }
}

function listen(line: string): void {
  const name = line.trim();
  const role = AGENTS[name];
  if (!role) return console.log(`The agents are ${Object.keys(AGENTS).join(", ")}.`);
  const now = running.get(name);
  if (!now) {
    console.log(`${name} is back`);
    return void start(name, role).catch(crash);
  }
  now.own.abort();
  running.delete(name);
  const lapse = `on #${now.task}. Its claim runs out within ${LEASE} seconds.`;
  return console.log(`${name} stopped ${now.task ? lapse : "before it had a task."}`);
}

function crash(error: unknown): void {
  if (stop.signal.aborted) return;
  // What a provider says about a key can have a part of the key in it.
  const { status, message } = error as { status?: number; message?: string };
  console.error(status === 401 ? "The model's provider doesn't accept your API key." : message);
  process.exitCode = 1;
  stop.abort();
}

/** What the agents of an earlier run left behind is about a copy that they don't have anymore. */
async function clean(): Promise<void> {
  const { tasks } = await root.view({ messages: "FALSE" });
  const over = ["completed", "failed", "canceled"];
  for (const { task, channel, owner, state } of tasks) {
    if (channel.startsWith("shop/") && owner.startsWith(`${you}/`) && !over.includes(state))
      await root.cancel(task, "The agents were started again");
  }
}

await clean();
const lead = root.as(`${you}/lead`);
const about = values.model ? `The agents run on \`${values.model}\`.` : SCRIPTED;
await lead.createTask(await lead.post(QUEUES.lead, `${GOAL}\n\n${about}`));

console.log(`${about}
They work in ${project.dir}

Watch them at http://localhost:5173
- Create a task there in #${QUEUES.worker}: Fix initials.test.js
- Type worker-1 and press Enter to stop it halfway through a task, and again to start it
- Press Ctrl-C to stop them all
`);

const input = createInterface({ input: stdin });
input.on("line", listen);
stop.signal.addEventListener("abort", () => input.close());

const tellYou = {
  name: "board_failures",
  query: "SELECT task FROM board.task.failed",
  key: "task",
  run: async ({ task }: { task?: unknown }) => {
    const { tasks } = await root.view({ messages: "FALSE", tasks: `t.task = ${Number(task)}` });
    if (tasks[0]?.state === "failed" && tasks[0].channel.startsWith("shop/"))
      await lead.reply(Number(task), `@${you} ${nameOf(tasks[0].agent ?? "")} couldn't do this.`);
  },
};
await Promise.all([
  watch(layer, tellYou, stop.signal),
  ...Object.entries(AGENTS).map(([name, role]) => start(name, role)),
]).catch(crash);
