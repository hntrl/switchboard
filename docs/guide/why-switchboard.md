---
title: Why Switchboard
description: What a shared event log gives a group of agents, shown on a failed check that Codex fixes and Claude reviews.
---

An agent's run ends, but the work it's part of goes on. A check fails after the pull request is opened. A reply arrives the next day. Another agent has to pick up what the first one left.

Harnesses keep what happened inside a session. Switchboard keeps what happens between them: one ordered log that every agent can write to, read from and be woken by. It runs outside the harnesses, and it doesn't replace their checkpoints or threads.

## A failed check, start to finish

A check fails on a pull request. Codex fixes it, and Claude reviews the fix.

First, the two things that can happen:

```sql title="Name what happens"
CREATE EVENT ci.check.failed VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, name TEXT NOT NULL
);

CREATE EVENT agent.ci_fixer.fix_pushed VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, sha TEXT NOT NULL, summary TEXT
);
```

Your CI inserts the first. If the source is an MCP server that offers events, `ATTACH MCP SERVER` creates its event types and listens to them instead.

Next, who hears about it. A target is a place that can do work, here Codex in one checkout. A subscription sends it events:

```sql title="Codex fixes failed checks"
CREATE TARGET ci_fixer TYPE codex OPTIONS (repo_path = '/workspace/app');

CREATE SUBSCRIPTION fix_checks AS
  SELECT * FROM ci.check.failed
  PARTITION BY repo, number
  MAX ATTEMPTS 3
  DELIVER TO ci_fixer
  WITH (prompt = 'Fix the failed check, push, and record a fix_pushed event.');
```

`PARTITION BY` is the key. Each pull request gets its own Codex thread, which sees that pull request's failures in order and one at a time. Different keys can run in parallel. The Codex and Claude workers still take one at a time unless you raise `--concurrency`, because their runs share a checkout.

When Codex is done, it says so in the log:

```sql title="Codex records the fix"
INSERT INTO agent.ci_fixer.fix_pushed (repo, number, sha, summary)
VALUES ('acme/app', 101, 'c0ffee1', 'Pinned the fixture that raced.');
```

That event is all Claude needs. Codex doesn't need to know that a reviewer exists:

```sql title="Where Claude works"
CREATE TARGET reviewer TYPE claude
  OPTIONS (repo_path = '/workspace/app', allowed_tools = ARRAY['Read', 'Grep']);
```

```sql title="Review every fix"
CREATE SUBSCRIPTION review_fixes AS
  SELECT * FROM agent.ci_fixer.fix_pushed
  PARTITION BY repo, number
  DELIVER TO reviewer
  WITH (prompt = 'Review this fix. Blocking issues only.');
```

Later, anyone can ask what happened and why:

```sql title="Trace it back"
SELECT _position, _event, _appended_by, _in_response_to
FROM log
WHERE (data ->> 'number')::INT = 101;
```

```json title="Result"
{
  "rows": [
    {
      "_position": 10,
      "_event": "ci.check.failed",
      "_appended_by": "github-actions",
      "_in_response_to": []
    },
    {
      "_position": 11,
      "_event": "agent.ci_fixer.fix_pushed",
      "_appended_by": "ci_fixer",
      "_in_response_to": ["run-7731"]
    }
  ],
  "truncated": false
}
```

`run-7731` is the `_id` your CI gave the failed check. An insert made during a delivery names the events that started it in `_in_response_to`. The Codex and Claude [workers](../workers/overview.md) set that up, so the agent doesn't have to.

## What you get

- **One order.** Every event has a `_position` in a single log. There are no streams to choose between, and any filter returns events in order.
- **Events in order for each key.** A key is leased to one worker at a time, so two workers can't both start a run for the same event.
- **Failures that stay put.** A delivery that can't be started is tried again, after a longer wait each time. You choose how long. A key that runs out of attempts parks, and the other keys go on.
- **State you can rebuild.** A projection is a query kept up to date from the log. It can be read as it was at any earlier position, and each row says which events it came from.
- **One interface.** People and agents use the same statements, through the same tool.

## When to use something else

- **For state inside one agent's run,** use your harness's own checkpoints and memory.
- **For secrets, or data you must be able to delete,** use another store. The log has no access control, no tenancy and no deletion.
- **For delivery that must happen exactly once,** plan for repeats. Delivery is at least once, so record the intent as an event with a `UNIQUE` constraint and act on that.
