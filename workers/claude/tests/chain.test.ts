/** The spec's chain: Codex fixes a failed check, and Claude reviews every fix. */
import * as codex from "@switchboard/codex";
import { harness as codexHarness } from "@switchboard/codex/testing";
import { serve } from "@switchboard/sdk";
import { connect, events, until } from "@switchboard/sdk/testing";
import assert from "node:assert/strict";
import { test } from "node:test";

import * as claude from "../src/index.js";
import { harness as claudeHarness } from "./harness.js";

/** Codex's own statements, on one line. */
const FIX = [
  // Later checks of the PR come back to this thread.
  `CREATE SUBSCRIPTION watch_9945 AS SELECT * FROM ci.check.*
   WHERE repo = 'acme/api' AND number = 9945
   DELIVER TO CURRENT WITH (prompt = 'Check that your fix worked.')`,
  `INSERT INTO agent.ci_fixer.fix_pushed (repo, number, sha, summary)
   VALUES ('acme/api', 9945, 'c0ffee1', 'Pinned the fixture that raced.')`,
]
  .join("; ")
  .replaceAll(/\s+/g, " ");
const REVIEW =
  "INSERT INTO agent.reviewer.reviewed (number, verdict) VALUES (9945, 'No blocking issues.')";

const quoted = (text: string) => `'${text.replaceAll("'", "''")}'`;

test("a failed check is fixed by Codex, reviewed by Claude, and checked again", async (t) => {
  const stop = new AbortController();
  const running: Promise<void>[] = [];
  t.after(async () => {
    stop.abort();
    await Promise.all(running);
  });
  const layer = await connect(t, "chain");
  const [fixer, reviewer] = [await codexHarness(t, "chain"), await claudeHarness(t, "chain")];
  await layer.runStatement(
    `CREATE EVENT ci.check.failed VERSION 1 (repo TEXT, number INT, name TEXT);
     CREATE EVENT ci.check.passed VERSION 1 (repo TEXT, number INT, name TEXT);
     CREATE EVENT agent.ci_fixer.fix_pushed VERSION 1 (
       repo TEXT, number INT, sha TEXT, summary TEXT
     );
     CREATE EVENT agent.reviewer.reviewed VERSION 1 (number INT, verdict TEXT);
     ${codex.TARGET_TYPE}
     ${claude.TARGET_TYPE}
     CREATE TARGET fixer TYPE codex OPTIONS (repo_path = '${fixer.repo}');
     CREATE TARGET reviewer TYPE claude OPTIONS (repo_path = '${reviewer.repo}');
     CREATE SUBSCRIPTION fix_ci AS
       SELECT * FROM ci.check.failed WHERE repo = 'acme/api'
       PARTITION BY repo, number DELIVER TO fixer
       WITH (prompt = ${quoted(`Fix the failing check.\nsql: ${FIX}`)});
     CREATE SUBSCRIPTION review_fixes AS
       SELECT * FROM agent.ci_fixer.fix_pushed
       PARTITION BY repo, number DELIVER TO reviewer
       WITH (prompt = ${quoted(`Review this fix. Blocking issues only.\nsql: ${REVIEW}`)});`,
  );
  const { signal } = stop;
  const fix = new codex.Worker(layer, fixer.options);
  const review = new claude.Worker(layer, reviewer.options);
  running.push(serve(layer, fix.deliver, { type: "codex", signal }));
  running.push(serve(layer, review.deliver, { type: "claude", signal }));

  const check = (event: string) =>
    layer.runStatement(
      `INSERT INTO ci.check.${event} (repo, number, name) VALUES ('acme/api', 9945, 'unit')`,
    );
  await check("failed");
  const reviewed = "SELECT * FROM agent.reviewer.reviewed";
  await until(async () => (await layer.select(reviewed)).length > 0);
  await check("passed");
  const [first, again] = await until(() => fixer.turns().length > 1 && fixer.turns());

  // Each step says which event it's in response to, back to the check.
  const caused = "SELECT _event, _id, _appended_by, _in_response_to FROM log WHERE _event =";
  const [failed] = await layer.select(`${caused} 'ci.check.failed'`);
  const [pushed] = await layer.select(`${caused} 'agent.ci_fixer.fix_pushed'`);
  const [verdict] = await layer.select(`${caused} 'agent.reviewer.reviewed'`);
  assert.deepEqual([pushed?._appended_by, pushed?._in_response_to], ["fixer", [failed?._id]]);
  assert.deepEqual([verdict?._appended_by, verdict?._in_response_to], ["reviewer", [pushed?._id]]);
  const [seen] = events(reviewer.turns()[0]?.prompts[0]) as Record<string, unknown>[];
  assert.equal(seen?.sha, "c0ffee1");

  // The check that passed went to the thread that made the fix.
  assert.equal(again?.prompts.length, 2);
  assert.equal(again?.prompts[0], first?.prompts[0]);
  assert.ok(again?.prompts[1]?.startsWith("Check that your fix worked.\n"));
});
