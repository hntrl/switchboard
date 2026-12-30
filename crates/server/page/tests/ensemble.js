/** An ensemble to look at: Codex fixes failed checks, and Claude reviews its fixes. */

import { Switchboard } from "@switchboard/sdk";
import { callTool } from "@switchboard/sdk/testing";

const DEFINITIONS = `
  CREATE EVENT ci.check.failed VERSION 1 (
    repo TEXT NOT NULL, number INT NOT NULL, name TEXT NOT NULL
  );
  CREATE EVENT ci.check.passed VERSION 1 (
    repo TEXT NOT NULL, number INT NOT NULL, name TEXT NOT NULL
  );
  CREATE EVENT agent.ci_fixer.fix_pushed VERSION 1 (
    repo TEXT NOT NULL, number INT NOT NULL, sha TEXT NOT NULL
  );
  CREATE EVENT agent.reviewer.fix_reviewed VERSION 1 (
    repo TEXT NOT NULL, number INT NOT NULL, verdict TEXT NOT NULL
  );
  CREATE TARGET TYPE codex VERSION 1 TARGET OPTIONS (repo_path TEXT NOT NULL)
    SUBSCRIPTION OPTIONS (prompt TEXT NOT NULL);
  CREATE TARGET TYPE claude VERSION 1 TARGET OPTIONS (repo_path TEXT NOT NULL)
    SUBSCRIPTION OPTIONS (prompt TEXT NOT NULL);
  CREATE TARGET ci_fixer TYPE codex OPTIONS (repo_path = '/workspace/app');
  CREATE TARGET reviewer TYPE claude OPTIONS (repo_path = '/workspace/app');
  CREATE SUBSCRIPTION fix_checks AS
    SELECT * FROM ci.check.failed PARTITION BY number
    MAX ATTEMPTS 2 RETRY AFTER 1 SECOND
    DELIVER TO ci_fixer WITH (prompt = 'Fix the check.');
  CREATE SUBSCRIPTION review_fixes AS
    SELECT * FROM agent.ci_fixer.fix_pushed PARTITION BY number
    DELIVER TO reviewer WITH (prompt = 'Review the fix.');
  CREATE PROJECTION checks AS
    SELECT repo, number, latest_by_position(_event) AS last FROM ci.check.* GROUP BY repo, number`;

/** How many events those are. */
export const DEFINED = 11;

/** @param {string} url */
export async function build(url) {
  const ci = new Switchboard(url, { worker: "ci" });
  await new Switchboard(url, { worker: "ada" }).runStatement(DEFINITIONS);
  /** @param {string} type @param {number} number */
  const check = (type, number) =>
    ci.runStatement(
      `INSERT INTO ci.check.${type} (repo, number, name) VALUES ('acme/app', ${number}, 'lint')`,
    );

  const worker = new Switchboard(url, { worker: "laptop" });
  /**
   * Takes a delivery, and has its run insert something. Without `sql`, it fails.
   * @param {string} subscription
   * @param {string} [sql]
   */
  const deliver = async (subscription, sql) => {
    const [lease] = await worker.take(subscription, { lease: 60, wait: 10 });
    if (!lease) throw new Error(`nothing for ${subscription}`);
    if (!sql) return worker.release(lease, "codex exited with status 1: the checkout is dirty");
    await worker.ack(lease);
    const { isError, content } = await callTool(worker.mcp(lease), sql);
    if (isError) throw new Error(content[0]?.text);
    return worker.release(lease);
  };

  await check("failed", 101);
  await deliver(
    "fix_checks",
    "INSERT INTO agent.ci_fixer.fix_pushed (repo, number, sha) VALUES ('acme/app', 101, 'c0ffee1')",
  );
  await check("passed", 101);
  await deliver(
    "review_fixes",
    `INSERT INTO agent.reviewer.fix_reviewed (repo, number, verdict)
     VALUES ('acme/app', 101, 'approved')`,
  );
  await check("failed", 102);
  await deliver("fix_checks");
  await deliver("fix_checks");
  return { check, deliver };
}
