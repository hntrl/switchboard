import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import process from "node:process";
import type { TestContext } from "node:test";

import { type PiTurn, model } from "./model.js";

export interface Harness {
  /** Pi's own directory: its settings and sessions. */
  home: string;
  /** An empty directory to work in. */
  repo: string;
  turns: PiTurn[];
}

/** Pi itself, which runs in this process, on a model that follows the script. */
export async function harness(t: TestContext): Promise<Harness> {
  const home = realpathSync(mkdtempSync(join(tmpdir(), "switchboard-pi-")));
  t.after(() => rmSync(home, { recursive: true, force: true, maxRetries: 5 }));
  const repo = join(home, "repo");
  mkdirSync(repo);
  process.env.PI_CODING_AGENT_DIR = home;
  const turns: PiTurn[] = [];
  const script = {
    baseUrl: await model(t, turns),
    api: "openai-completions",
    apiKey: "none",
    models: [{ id: "one" }, { id: "two" }],
  };
  writeFileSync(join(home, "models.json"), JSON.stringify({ providers: { script } }));
  writeFileSync(
    join(home, "settings.json"),
    JSON.stringify({ defaultProvider: "script", defaultModel: "one" }),
  );
  return { home, repo, turns };
}
