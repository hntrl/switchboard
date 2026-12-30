import { type Options } from "@anthropic-ai/claude-agent-sdk";
import { LIVE, type Line, type Transcript, transcript } from "@switchboard/sdk/transcript";
import { mkdtempSync, mkdirSync, realpathSync, rmSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";
import { type TestContext } from "node:test";

import { model } from "./model.js";

export interface Harness extends Pick<Transcript, "starts" | "turns"> {
  /** An empty directory to work in. */
  repo: string;
  options: Options;
}

/**
 * Claude Code as transcripts/`name`.jsonl has it, or with `SWITCHBOARD_LIVE` the real one, on a
 * model that follows the script.
 */
export async function harness(t: TestContext, name: string): Promise<Harness> {
  const home = realpathSync(mkdtempSync(join(tmpdir(), "switchboard-claude-")));
  const { executable, note, starts, turns } = transcript(t, {
    home,
    file: new URL(`../../tests/transcripts/${name}.jsonl`, import.meta.url),
    binary: () => {
      const sdk = createRequire(import.meta.resolve("@anthropic-ai/claude-agent-sdk"));
      const { platform, arch } = process;
      return sdk.resolve(`@anthropic-ai/claude-agent-sdk-${platform}-${arch}/claude`);
    },
    // The SDK looks for sessions in these.
    files: "projects/*/*.jsonl",
    trim,
  });
  t.after(() => rmSync(home, { recursive: true, force: true, maxRetries: 5 }));
  const repo = join(home, "repo");
  mkdirSync(repo);
  // The SDK looks for sessions where this process's environment says.
  process.env.CLAUDE_CONFIG_DIR = home;
  const env = {
    PATH: process.env.PATH,
    HOME: home,
    CLAUDE_CONFIG_DIR: home,
    ANTHROPIC_API_KEY: "none",
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
    ...(LIVE ? { ANTHROPIC_BASE_URL: await model(t, note) } : {}),
  };
  return { repo, options: { env, pathToClaudeCodeExecutable: executable }, starts, turns };
}

/** Leaves out Claude's own prompts: what each command and agent does, and what the model is told. */
function trim(line: Line): Line | undefined {
  if (typeof line === "string") return line;
  // A line of a session's file. The SDK only needs to see what was said.
  if ("sessionId" in line) return line.type === "user" ? line : undefined;
  if (line.type !== "control_response") return line;
  const { response, ...rest } = line as { response: { response: object } };
  const settings = { ...response.response, commands: [], agents: [], models: [] };
  return { ...rest, response: { ...response, response: settings } };
}
