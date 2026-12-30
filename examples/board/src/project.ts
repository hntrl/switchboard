/** The sample project, in a copy of its own that the agents can change. */
import { execFile } from "node:child_process";
import { cp, mkdtemp, readdir, realpath } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { env, execPath } from "node:process";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const SAMPLE = fileURLToPath(new URL("../sample", import.meta.url));

/** How the tests in one file went. */
export interface TestRun {
  test: string;
  passed: number;
  failed: { name: string; error: string }[];
}

export class Project {
  /** The copy that the agents work on. It's a Git repository. */
  readonly dir: string;
  readonly #original: string;

  private constructor(root: string) {
    this.dir = join(root, "shop");
    this.#original = join(root, "original");
  }

  static async copy(): Promise<Project> {
    const project = new Project(await realpath(await mkdtemp(join(tmpdir(), "board-"))));
    await cp(SAMPLE, project.#original, { recursive: true });
    await cp(SAMPLE, project.dir, { recursive: true });
    await project.#git("init", "--quiet");
    await project.commit("The shop, with its bugs");
    return project;
  }

  /** Runs one file of tests, or all of them. `original` is the project from before any change. */
  async run(test?: string, original = false): Promise<TestRun[]> {
    const dir = original ? this.#original : this.dir;
    const tests = (await readdir(join(dir, "test"))).toSorted();
    if (test && !tests.includes(test))
      throw new Error(`There's no "${test}". The tests are ${tests.join(", ")}.`);
    return Promise.all((test ? [test] : tests).map((name) => runFile(dir, name)));
  }

  /** What changed in the file that a test is for, and in any of the tests. */
  async changes(test: string): Promise<string> {
    return this.#git("diff", "HEAD", "--", `src/${test.replace(".test", "")}`, "test");
  }

  /**
   * Commits everything but the files that the tests in `without` are for, and returns the commit's
   * id. If that leaves nothing, it's `undefined`.
   */
  async commit(message: string, without: string[] = []): Promise<string | undefined> {
    const left = without.map((test) => `:!src/${test.replace(".test", "")}`);
    await this.#git("add", "--all", "--", ".", ...left);
    if (!(await this.#git("diff", "--cached", "--name-only"))) return undefined;
    await this.#git("commit", "--quiet", "--message", message);
    return (await this.#git("rev-parse", "--short", "HEAD")).trim();
  }

  async #git(...args: string[]): Promise<string> {
    // Your own name, signing key and hooks have no part in this.
    const settings = ["user.name=board", "user.email=board@localhost", "commit.gpgsign=false"];
    const { stdout } = await promisify(execFile)(
      "git",
      [...settings, "core.hooksPath="].flatMap((setting) => ["-c", setting]).concat(args),
      { cwd: this.dir },
    );
    return stdout;
  }
}

/**
 * An agent may have written what this runs, so it can only read the project, and it doesn't get
 * your environment, which can have keys in it.
 */
function runFile(dir: string, test: string): Promise<TestRun> {
  const args = ["--permission", `--allow-fs-read=${dir}`, "--test-reporter=tap"];
  return new Promise((resolve) => {
    execFile(
      execPath,
      [...args, join(dir, "test", test)],
      { cwd: dir, env: { PATH: env["PATH"] }, timeout: 20_000 },
      (error, stdout, stderr) => {
        const failed = [...stdout.matchAll(/^not ok \d+ - (.*)\n([^]*?)^ {2}\.\.\.$/gm)].map(
          ([, name = "", details = ""]) => ({
            name: name.replaceAll("\\", ""),
            error:
              /error: (?:\|-\n)?([^]*?)\n {2}code:/
                .exec(details)?.[1]
                ?.replaceAll(/^ {4}/gm, "")
                .trim() ?? "It failed.",
          }),
        );
        if (error && failed.length === 0)
          failed.push({ name: "running the file", error: stderr.slice(0, 500) || error.message });
        resolve({ test, passed: Number(/^# pass (\d+)$/m.exec(stdout)?.[1] ?? 0), failed });
      },
    );
  });
}

/** Such as `3 of 4 tests pass`. */
export function count(runs: TestRun[]): string {
  const passed = runs.reduce((sum, run) => sum + run.passed, 0);
  const failed = runs.reduce((sum, run) => sum + run.failed.length, 0);
  return `${passed} of ${passed + failed} tests pass`;
}
