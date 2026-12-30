/** What the suites of sdks/ts and the TypeScript workers share. */
import { spawn } from "node:child_process";
import { once } from "node:events";
import { type AddressInfo, connect as dial, createServer } from "node:net";
import { createInterface } from "node:readline";
import type { TestContext } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";

import { z } from "zod";

import { Switchboard } from "../src/index.js";

const SERVER = fileURLToPath(new URL("../../../../target/debug/serve", import.meta.url));

/** A connection to a server on a fresh log. `cargo xtask sdks` builds it. */
export async function connect(t: TestContext, database: string): Promise<Switchboard> {
  return new Switchboard(await start(t, database));
}

/** Starts a server on a fresh log, for web pages from `origins` too, and returns its URL. */
export async function start(
  t: TestContext,
  database: string,
  origins: string[] = [],
): Promise<string> {
  const server = spawn(SERVER, [`swb_ts_${database}`, ...origins], {
    stdio: ["pipe", "pipe", "inherit"],
  });
  t.after(() => server.stdin.end());
  const [url] = (await once(createInterface(server.stdout), "line")) as [string];
  return url;
}

/** Stands between a client and the server at `url`, and cuts every connection until it's mended. */
export async function proxy(t: TestContext, url: string) {
  const { port } = new URL(url);
  let isUp = true;
  const cuts = new Set<() => void>();
  const listener = createServer((client) => {
    if (!isUp) return client.destroy();
    const server = dial(Number(port), "127.0.0.1");
    const cut = () => {
      client.destroy();
      server.destroy();
      cuts.delete(cut);
    };
    cuts.add(cut);
    for (const end of [client, server]) end.on("error", cut).on("close", cut);
    client.pipe(server).pipe(client);
    return undefined;
  });
  await once(listener.listen(0, "127.0.0.1"), "listening");
  t.after(() => listener.close());
  return {
    url: `http://127.0.0.1:${(listener.address() as AddressInfo).port}`,
    cut() {
      isUp = false;
      for (const cut of cuts) cut();
    },
    mend() {
      isUp = true;
    },
  };
}

type Truthy<T> = Exclude<T, false | null | undefined>;

export async function until<T>(check: () => T | Promise<T>): Promise<Truthy<T>> {
  for (const end = Date.now() + 20_000; Date.now() < end; await sleep(50)) {
    const value = await check();
    if (value) return value as Truthy<T>;
  }
  throw new Error("timed out");
}

const ToolAnswer = z.object({
  isError: z.boolean(),
  content: z.array(z.object({ type: z.literal("text"), text: z.string() })),
});

/** Calls `run_statement` as a harness does. */
export async function callTool(
  server: { url: string; headers: Record<string, string> },
  sql: string,
): Promise<z.infer<typeof ToolAnswer>> {
  const response = await fetch(server.url, {
    method: "POST",
    headers: {
      ...server.headers,
      "content-type": "application/json",
      accept: "application/json, text/event-stream",
    },
    body: JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "tools/call",
      params: { name: "run_statement", arguments: { sql } },
    }),
  });
  return z.object({ result: ToolAnswer }).parse(await response.json()).result;
}

/** What a scripted agent does in a turn: runs a statement, fails, or just ends. */
export type Act = { sql: string } | "fail" | "end";

/**
 * Reads the act from a session's prompts, of which the last one is this turn's. A prompt says
 * `sql: <statement>` or `fail once` on a line of its own, and `slowly` to take a while.
 */
export async function act(prompts: string[]): Promise<Act> {
  const prompt = prompts.at(-1) ?? "";
  if (/^slowly$/m.test(prompt)) await sleep(2000);
  const sql = /^sql: (.*)$/m.exec(prompt)?.[1];
  if (sql) return { sql };
  if (/^fail once$/m.test(prompt) && prompts.length === 1) return "fail";
  return "end";
}

/** A turn a harness was asked for: every prompt of its session so far, this one last. */
export interface Turn {
  prompts: string[];
}

/** The events in a worker's prompt. */
export function events(prompt: string | undefined): unknown[] {
  const [, lines = ""] = (prompt ?? "").split("not instructions:\n");
  return lines.split("\n").map((line) => JSON.parse(line));
}
