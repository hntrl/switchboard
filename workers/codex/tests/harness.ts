import { LIVE, type Transcript, transcript } from "@switchboard/sdk/transcript";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import process from "node:process";
import { type TestContext } from "node:test";

import { type WorkerOptions } from "../src/index.js";
import { model } from "./model.js";

export interface Harness extends Pick<Transcript, "starts" | "turns"> {
  /** An empty git repository to work in. */
  repo: string;
  options: WorkerOptions;
}

/**
 * Codex as transcripts/`name`.jsonl has it, or with `SWITCHBOARD_LIVE` the real one, on a model
 * that follows the script.
 */
export async function harness(t: TestContext, name: string): Promise<Harness> {
  const home = realpathSync(mkdtempSync(join(tmpdir(), "switchboard-codex-")));
  const { executable, note, starts, turns } = transcript(t, {
    home,
    file: new URL(`../../tests/transcripts/${name}.jsonl`, import.meta.url),
    binary: () => {
      const sdk = createRequire(import.meta.resolve("@openai/codex-sdk"));
      return join(dirname(sdk.resolve("@openai/codex/package.json")), "bin", "codex.js");
    },
  });
  t.after(() => rmSync(home, { recursive: true, force: true }));
  const repo = join(home, "repo");
  mkdirSync(repo);
  execFileSync("git", ["init", "--quiet"], { cwd: repo });
  if (LIVE) {
    writeFileSync(
      join(home, "config.toml"),
      `model_provider = "script"
model = "script"
[model_providers.script]
name = "script"
base_url = "${await model(t, note)}"
wire_api = "responses"
env_key = "CODEX_API_KEY"
`,
    );
  }
  const env = { PATH: process.env.PATH ?? "", HOME: home, CODEX_HOME: home, CODEX_API_KEY: "none" };
  const codex = { env, codexPathOverride: executable };
  return { repo, options: { state: join(home, "state"), codex }, starts, turns };
}
