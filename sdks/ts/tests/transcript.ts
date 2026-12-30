/**
 * Transcripts of a harness's binary, one file per test: how it was started, what it read and
 * printed, and what its model was asked. With `SWITCHBOARD_LIVE` a test runs the real binary and
 * records them. Otherwise it replays them, and fails when the worker doesn't do what it did then.
 */
import { spawn } from "node:child_process";
import {
  appendFileSync,
  existsSync,
  globSync,
  mkdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { dirname, join } from "node:path";
import process from "node:process";
import { createInterface } from "node:readline";
import { type TestContext } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";

import { type Turn, callTool } from "./testing.js";

export const LIVE = Boolean(process.env.SWITCHBOARD_LIVE);

/** A line of JSON, or of text. */
export type Line = string | Record<string, unknown>;

/** `env` has only the variables the worker adds for the layer. */
export interface Start {
  cwd: string;
  args: string[];
  env: Record<string, string>;
}

export type Entry =
  | { start: Start }
  | { in: Line }
  | { out: Line }
  /** The model was asked for a turn, with these prompts. */
  | { asked: string[] }
  /** The model called the layer's tool, that many milliseconds after it was asked. */
  | { call: string; after: number }
  /** What the run added to a file of the harness's that the worker reads. */
  | { file: string; added: Line[] }
  | { exit: number; stderr?: string };

export interface Options {
  /** The harness's own directory. */
  home: string;
  /** The transcript. */
  file: URL;
  /** Finds the real binary. */
  binary(): string;
  /** Which files in `home` the worker reads. */
  files?: string;
  /** Leaves out of a line what no worker needs. Without a result, the whole line. */
  trim?(line: Line): Line | undefined;
}

export interface Transcript {
  /** What to start instead of the real binary. */
  executable: string;
  /** Adds what the model saw or did. */
  note(entry: Entry): void;
  starts(): Start[];
  turns(): Turn[];
}

/** Call it before anything that deletes `home` when the test ends. */
export function transcript(t: TestContext, options: Options): Transcript {
  const { home, file, binary, files } = options;
  const executable = join(home, "harness.mjs");
  const call = LIVE
    ? `record(${JSON.stringify([home, binary(), files])})`
    : `replay(${JSON.stringify([home, fileURLToPath(file)])})`;
  const script = `#!${process.execPath}\nimport * as transcript from ${JSON.stringify(import.meta.url)};\nawait transcript.${call};\n`;
  writeFileSync(executable, script, { mode: 0o755 });
  writeFileSync(join(home, NAMES), JSON.stringify(directories(home)));
  const happened = () => {
    const problem = join(home, PROBLEM);
    if (existsSync(problem)) throw new Error(readFileSync(problem, "utf8"));
    return read(join(home, LOG));
  };
  t.after(() => {
    if (LIVE) {
      mkdirSync(new URL(".", file), { recursive: true });
      const lines = shareable(home, happened(), options.trim);
      if (lines.length > 0) writeFileSync(file, `${lines.join("\n")}\n`);
      return;
    }
    const [ran, recorded] = [happened(), read(file)].map((all) => runs(all).length);
    if (ran !== recorded) throw new Error(`${ran} of the transcript's ${recorded} runs happened`);
  });
  return {
    executable,
    note: (entry) => note(home, entry),
    starts: () => happened().flatMap((entry) => ("start" in entry ? [entry.start] : [])),
    turns: () =>
      happened().flatMap((entry) => ("asked" in entry ? [{ prompts: entry.asked }] : [])),
  };
}

const LOG = "transcript.jsonl";
const NAMES = "names.json";
const PROBLEM = "problem.txt";

/** `run` is the process that notes it. The model doesn't know which one it's asked by. */
function note(home: string, entry: Entry, run?: number): void {
  appendFileSync(join(home, LOG), `${JSON.stringify({ run, ...entry })}\n`);
}

function read(file: string | URL): Entry[] {
  if (!existsSync(file)) return [];
  const lines = readFileSync(file, "utf8").split("\n");
  return lines.filter(Boolean).map((line) => JSON.parse(line));
}

function runs(entries: Entry[]): Entry[][] {
  const starts = entries.flatMap((entry, at) => ("start" in entry ? [at] : []));
  return starts.map((start, at) => entries.slice(start, starts[at + 1]));
}

/** Reads a harness's own JSON. An event in a prompt stays text. */
function parse(line: string): Line {
  const read = line.startsWith("{") ? JSON.parse(line) : {};
  return "type" in read ? read : line;
}

/** The variables that hold the headers of the layer's MCP server. */
const added = (env: NodeJS.ProcessEnv) =>
  Object.fromEntries(
    Object.entries(env).filter(([name]) => name.startsWith("SWITCHBOARD_HEADER_")),
  ) as Record<string, string>;

/** One run after another. In the log, a run can start before the last one's process ended. */
function inOrder(entries: (Entry & { run?: number })[]): Entry[] {
  const byRun = new Map<number, Entry[]>();
  let latest = 0;
  for (const { run, ...entry } of entries) {
    if (run && "start" in entry) byRun.set((latest = run), []);
    byRun.get(run ?? latest)?.push(entry as Entry);
  }
  return [...byRun.values()].flat();
}

/** Runs the real binary, and notes what goes through. */
export async function record([home, binary, files]: [string, string, string?]): Promise<void> {
  const args = process.argv.slice(2);
  const add = (entry: Entry) => note(home, entry, process.pid);
  add({ start: { cwd: process.cwd(), args, env: added(process.env) } });
  const child = spawn(binary, args);
  for (const signal of ["SIGINT", "SIGTERM"] as const) {
    process.on(signal, () => child.kill(signal));
  }
  pass(process.stdin, child.stdin, (line) => add({ in: parse(line) }));
  pass(child.stdout, process.stdout, (line) => add({ out: parse(line) }));
  let stderr = "";
  child.stderr.setEncoding("utf8").on("data", (text: string) => {
    stderr += text;
    process.stderr.write(text);
  });
  const exit = await new Promise<number>((resolve) => {
    child.on("close", (code) => resolve(code ?? 1));
  });
  for (const file of files ? globSync(files, { cwd: home }) : []) {
    const known = read(join(home, LOG)).flatMap((entry) =>
      "file" in entry && entry.file === file ? entry.added : [],
    );
    const lines = readFileSync(join(home, file), "utf8").trimEnd().split("\n");
    add({ file, added: lines.slice(known.length).map(parse) });
  }
  add(exit ? { exit, stderr } : { exit });
  process.exit(exit);
}

/** Notes each line before it goes on, so they're in the order that one led to another. */
function pass(
  from: NodeJS.ReadableStream,
  to: NodeJS.WritableStream,
  each: (line: string) => void,
): void {
  let rest = "";
  from.setEncoding("utf8");
  from.on("data", (text: string) => {
    const lines = (rest + text).split("\n");
    rest = lines.pop() ?? "";
    lines.forEach(each);
    to.write(text);
  });
  from.on("end", () => {
    if (rest) each(rest);
    if (to !== process.stdout) to.end();
  });
}

/** What's different every time, and in a transcript is a name like `{{id1}}`. */
const VOLATILE = Object.entries({
  token: /(?<="(?:Switchboard-Token|SWITCHBOARD_HEADER_\d+)":")[^"]+/g,
  request: /(?<="request_id":")[^"]+/g,
  server: /http:\/\/127\.0\.0\.1:\d+/g,
  id: /[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}/g,
  caller: /\b[\da-f]{32}\b/g,
  time: /\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d(?::\d\d)?)/g,
  // Of an event in a prompt. It moves when the layer adds events of its own.
  position: /(?<=\\"_position\\":)\d+/g,
});

/** Where things are here. Claude names a session's directory after the one it works in. */
const directories = (home: string) => ({
  home,
  dashed: home.replaceAll(/[^a-zA-Z0-9]/g, "-"),
  worker: process.cwd(),
});

/**
 * The lines of a transcript. What the binary was given gets a name, so that a replay can be given
 * something else. What it made up itself, like the id of a thread, stays: a replay gives the same.
 */
function shareable(home: string, entries: Entry[], trim: Options["trim"]): string[] {
  const names = new Map<string, string>();
  const counts = new Map<string, number>();
  let printed = "";
  return inOrder(entries).map((entry) => {
    let kept = entry;
    if (trim && "out" in entry) kept = { out: trim(entry.out) ?? "" };
    if (trim && "file" in entry) {
      kept = { ...entry, added: entry.added.map(trim).filter((line) => line !== undefined) };
    }
    let text = JSON.stringify(kept);
    if ("out" in entry) printed += text;
    for (const [name, path] of Object.entries(directories(home))) {
      text = text.replaceAll(path, `{{${name}}}`);
    }
    const isGiven = "start" in entry || "in" in entry;
    for (const [kind, pattern] of VOLATILE) {
      text = text.replaceAll(pattern, (value) => {
        const isItsOwn = kind === "id" && printed.includes(value);
        if (isGiven && !isItsOwn && !names.has(value)) {
          const count = (counts.get(kind) ?? 0) + 1;
          counts.set(kind, count);
          names.set(value, `{{${kind}${count}}}`);
        }
        return names.get(value) ?? value;
      });
    }
    return text;
  });
}

/** Stands in for the real binary, in the next run of a transcript. */
export async function replay([home, file]: [string, string]): Promise<void> {
  try {
    process.exitCode = await play(home, file);
  } catch (error) {
    const problem = `${file}: ${(error as Error).message}`;
    appendFileSync(join(home, PROBLEM), `${problem}\n`);
    console.error(problem);
    process.exitCode = 1;
  }
  // The worker may still have stdin open.
  process.stdin.destroy();
}

async function play(home: string, file: string): Promise<number> {
  const run = runs(read(file))[runs(read(join(home, LOG))).length];
  if (!run) throw new Error("the transcript has no more runs");
  const names = JSON.parse(readFileSync(join(home, NAMES), "utf8")) as Record<string, string>;
  const input = createInterface(process.stdin)[Symbol.asyncIterator]();
  let token = "";
  for (const entry of run) {
    if ("start" in entry || "in" in entry) {
      const given =
        "start" in entry
          ? { start: { cwd: process.cwd(), args: process.argv.slice(2), env: added(process.env) } }
          : { in: parse((await input.next()).value ?? "") };
      const found = match(JSON.stringify(entry), JSON.stringify(given), names);
      Object.assign(names, found);
      token = Object.entries(found).find(([name]) => name.startsWith("token"))?.[1] ?? token;
      writeFileSync(join(home, NAMES), JSON.stringify(names));
    }
    const filled: Entry = JSON.parse(
      JSON.stringify(entry).replaceAll(NAME, (_, name: string) => names[name] ?? ""),
    );
    if ("call" in filled) await sleep(filled.after);
    note(home, filled);
    if ("out" in filled) {
      const line = typeof filled.out === "string" ? filled.out : JSON.stringify(filled.out);
      process.stdout.write(`${line}\n`);
    } else if ("call" in filled) {
      // The real one's call was recorded. This one is so the layer gets it too.
      const server = { url: `${names.server1}/mcp`, headers: { "Switchboard-Token": token } };
      const { isError, content } = await callTool(server, filled.call);
      if (isError) throw new Error(`the layer refused a statement: ${content[0]?.text}`);
    } else if ("file" in filled) {
      const path = join(home, filled.file);
      mkdirSync(dirname(path), { recursive: true });
      for (const line of filled.added) appendFileSync(path, `${JSON.stringify(line)}\n`);
    } else if ("exit" in filled) {
      if (filled.stderr) process.stderr.write(filled.stderr);
      return filled.exit;
    }
  }
  throw new Error("the transcript ends before the run does");
}

const NAME = /\{\{(\w+)\}\}/g;

/** What the new names of `recorded` stand for in `given`, which has to be the same otherwise. */
function match(
  recorded: string,
  given: string,
  names: Record<string, string>,
): Record<string, string> {
  const literal = (text: string) => text.replaceAll(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const found = new Set<string>();
  // Every other part is a name.
  const pattern = recorded.split(NAME).map((part, at) => {
    if (at % 2 === 0) return literal(part);
    if (names[part] !== undefined) return literal(names[part]);
    if (found.has(part)) return `\\k<${part}>`;
    found.add(part);
    return `(?<${part}>[^"\\\\]+?)`;
  });
  const matched = new RegExp(`^${pattern.join("")}$`).exec(given);
  if (matched) return { ...matched.groups };
  throw new Error(`the worker did something else than when this was recorded.
recorded: ${recorded}
now:      ${given}
If that's what it should do, record the transcripts again: see the worker's AGENTS.md.`);
}
