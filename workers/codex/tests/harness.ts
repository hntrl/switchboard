import { existsSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";
import type { TestContext } from "node:test";

import type { Turn } from "@switchboard/sdk/testing";

import type { WorkerOptions } from "../src/index.js";
import { model } from "./model.js";

export const LIVE = Boolean(process.env.SWITCHBOARD_LIVE);

/** Codex as the stand-in knows it was started. The real one's model sees only the prompts. */
export type CodexTurn = Turn & { cwd?: string; sandbox?: string; model?: string };

export interface Harness {
  /** An empty git repository to work in. */
  repo: string;
  options: WorkerOptions;
  turns(): CodexTurn[];
}

/** The stand-in, or with `SWITCHBOARD_LIVE` the real Codex on a model that follows the script. */
export async function harness(t: TestContext): Promise<Harness> {
  const home = mkdtempSync(join(tmpdir(), "switchboard-codex-"));
  t.after(() => rmSync(home, { recursive: true, force: true }));
  const repo = join(home, "repo");
  mkdirSync(repo);
  execFileSync("git", ["init", "--quiet"], { cwd: repo });
  const env = { PATH: process.env.PATH ?? "", HOME: home, CODEX_HOME: home, CODEX_API_KEY: "none" };
  const state = join(home, "state");
  if (LIVE) {
    const turns: Turn[] = [];
    const url = await model(t, turns);
    writeFileSync(
      join(home, "config.toml"),
      `model_provider = "script"
model = "script"
[model_providers.script]
name = "script"
base_url = "${url}"
wire_api = "responses"
env_key = "CODEX_API_KEY"
`,
    );
    return { repo, options: { state, codex: { env } }, turns: () => turns };
  }
  const binary = join(home, "codex");
  const script = new URL("./stand-in.js", import.meta.url).href;
  writeFileSync(binary, `#!${process.execPath}\nimport(${JSON.stringify(script)});\n`, {
    mode: 0o755,
  });
  const log = join(home, "turns.jsonl");
  return {
    repo,
    options: { state, codex: { env, codexPathOverride: binary } },
    turns: () =>
      existsSync(log)
        ? readFileSync(log, "utf8")
            .trim()
            .split("\n")
            .map((line) => JSON.parse(line))
        : [],
  };
}
