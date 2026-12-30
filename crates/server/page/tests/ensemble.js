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
    DELIVER TO ci_fixer WITH (prompt = 'Fix the check.');
  CREATE SUBSCRIPTION review_fixes AS
    SELECT * FROM agent.ci_fixer.fix_pushed PARTITION BY number
    DELIVER TO reviewer WITH (prompt = 'Review the fix.');
  CREATE PROJECTION checks AS
    SELECT repo, number, latest_by_position(_event) AS last FROM ci.check.* GROUP BY repo, number`;

/** How many events those are. */
export const DEFINED = 11;

/** Defines it, and takes one failed check through both agents. @param {string} url */
export async function build(url) {
  const ci = new Switchboard(url, { worker: "ci" });
  await new Switchboard(url, { worker: "ada" }).runStatement(DEFINITIONS);
  const worker = new Switchboard(url, { worker: "laptop" });
  /** What a subscription starts writes something. @param {string} subscription @param {string} sql */
  const deliver = async (subscription, sql) => {
    const [lease] = await worker.take(subscription, { lease: 60, wait: 10 });
    if (!lease) throw new Error(`nothing for ${subscription}`);
    await worker.ack(lease);
    const { isError, content } = await callTool(worker.mcp(lease), sql);
    if (isError) throw new Error(content[0]?.text);
    await worker.release(lease);
  };

  await ci.runStatement(
    "INSERT INTO ci.check.failed (repo, number, name) VALUES ('acme/app', 101, 'lint')",
  );
  await deliver(
    "fix_checks",
    "INSERT INTO agent.ci_fixer.fix_pushed (repo, number, sha) VALUES ('acme/app', 101, 'c0ffee1')",
  );
  await ci.runStatement(
    "INSERT INTO ci.check.passed (repo, number, name) VALUES ('acme/app', 101, 'lint')",
  );
  await deliver(
    "review_fixes",
    `INSERT INTO agent.reviewer.fix_reviewed (repo, number, verdict)
     VALUES ('acme/app', 101, 'approved')`,
  );
}
