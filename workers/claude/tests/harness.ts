import { existsSync, mkdtempSync, mkdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";
import type { TestContext } from "node:test";
import { fileURLToPath } from "node:url";

import type { Options } from "@anthropic-ai/claude-agent-sdk";
import type { Turn } from "@switchboard/sdk/testing";

import { model } from "./model.js";

export const LIVE = Boolean(process.env.SWITCHBOARD_LIVE);

/** Claude as the stand-in knows it was started. The real one's model sees only the prompts. */
export type ClaudeTurn = Turn & { cwd?: string; tools?: string; mode?: string; model?: string };

export interface Harness {
  /** An empty directory to work in. */
  repo: string;
  options: Options;
  turns(): ClaudeTurn[];
}

/** The stand-in, or with `SWITCHBOARD_LIVE` the real Claude Code on a model that follows the script. */
export async function harness(t: TestContext): Promise<Harness> {
  const home = realpathSync(mkdtempSync(join(tmpdir(), "switchboard-claude-")));
  t.after(() => rmSync(home, { recursive: true, force: true, maxRetries: 5 }));
  const repo = join(home, "repo");
  mkdirSync(repo);
  // The SDK looks for sessions where this process's environment says.
  process.env.CLAUDE_CONFIG_DIR = home;
  const env = { PATH: process.env.PATH, HOME: home, CLAUDE_CONFIG_DIR: home };
  if (LIVE) {
    const turns: Turn[] = [];
    const scripted = {
      ANTHROPIC_BASE_URL: await model(t, turns),
      ANTHROPIC_API_KEY: "none",
      CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
    };
    return { repo, options: { env: { ...env, ...scripted } }, turns: () => turns };
  }
  const log = join(home, "turns.jsonl");
  const standIn = fileURLToPath(new URL("./stand-in.js", import.meta.url));
  return {
    repo,
    options: { env, pathToClaudeCodeExecutable: standIn },
    turns: () =>
      existsSync(log)
        ? readFileSync(log, "utf8")
            .trim()
            .split("\n")
            .map((line) => JSON.parse(line))
        : [],
  };
}
