/** Adds some tasks, and starts agents that share them out. Their work is a timer, so it needs no key. */
import { readFile } from "node:fs/promises";
import { argv, stdin } from "node:process";
import { createInterface } from "node:readline";
import { setTimeout as sleep } from "node:timers/promises";
import { parseArgs } from "node:util";

import { Switchboard } from "@switchboard/sdk";

import { addTask, available, claim, complete, renew } from "./queue.ts";

/** Each task, and how many seconds it takes. */
const WORK: Record<string, number> = {
  "Fix the flaky checkout test": 14,
  "Bump the date library": 7,
  "Write the release notes": 17,
  "Find the slow query": 11,
  "Remove the old feature flag": 8,
  "Reproduce the login bug": 15,
  "Translate the error messages": 10,
  "Tidy up the README": 6,
};

const AGENTS = ["ada", "bob", "cyd"];

/** Seconds that a claim lasts, unless it's renewed. */
const HOLD = 9;

const { values: options } = parseArgs({
  args: argv.slice(2),
  options: {
    url: { type: "string", default: "http://127.0.0.1:7922" },
    /** 0.1 is ten times as fast. */
    pace: { type: "string", default: "1" },
  },
});
const pace = Number(options.pace);

/** Takes tasks until they're all done. Once `stopped` aborts, it says nothing more to anyone. */
async function work(agent: string, stopped: AbortSignal): Promise<void> {
  const layer = new Switchboard(options.url, { worker: agent });
  const pause = (seconds: number) => sleep(seconds * pace * 1000, undefined, { signal: stopped });
  const log = (what: string) => console.log(`${agent} ${what}`);
  for (;;) {
    const [next] = await available(layer);
    stopped.throwIfAborted();
    if (!next) {
      const [left] = await layer.select("SELECT count(*) AS n FROM tasks WHERE status = 'claimed'");
      if (!left?.n) return;
      await pause(1);
      continue;
    }
    const mine = await claim(layer, next.task, agent, HOLD * pace);
    if (!mine) continue;
    log(next.agent ? `took over "${next.title}" from ${next.agent}` : `claimed "${next.title}"`);
    let isMine = true;
    for (let left = WORK[next.title] ?? 5; isMine && left > 0; left -= HOLD / 3) {
      await pause(Math.min(left, HOLD / 3));
      isMine = await renew(layer, mine, HOLD * pace);
    }
    if (isMine) isMine = await complete(layer, mine);
    log(isMine ? `completed "${next.title}"` : `lost "${next.title}"`);
  }
}

const layer = new Switchboard(options.url);
if (!(await layer.select("SELECT name FROM system.projections WHERE name = 'tasks'")).length) {
  await layer.runStatement(await readFile(new URL("../schema.sql", import.meta.url), "utf8"));
}
for (const title of Object.keys(WORK)) await addTask(layer, title);

const running = new Map(AGENTS.map((agent) => [agent, new AbortController()]));
const terminal = createInterface({ input: stdin });
terminal.on("line", (name) => {
  if (!running.has(name)) return;
  running.get(name)?.abort();
  console.log(`${name} stopped`);
});
console.log(`Type a name to stop that agent: ${AGENTS.join(", ")}`);
await Promise.all(
  [...running].map(async ([agent, { signal }]) => {
    try {
      await work(agent, signal);
    } catch (error) {
      if (!signal.aborted) throw error;
    }
  }),
);
terminal.close();
