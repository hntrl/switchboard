---
title: Claude
description: Run Claude on events, with a session for each key and a query for each delivery.
---

The Claude worker serves targets of type `claude`, using the Claude Agent SDK. Each key of a subscription gets a session, unless the subscription [names one](overview.md#threads), and each delivery is a query in it.

## Start the worker

```sh
pnpm --filter "@switchboard/claude..." install
pnpm --filter "@switchboard/claude..." build
node workers/claude/dist/src/main.js --url http://127.0.0.1:7922
```

It needs Node 20 or newer, and uses your Claude login or API key.

| option | |
| --- | --- |
| `--url` | the Switchboard server. `SWITCHBOARD_URL` works too |
| `--target` | serve only this target. Repeat it for more. All `claude` targets by default |
| `--concurrency` | queries at once for each subscription, 1 by default |

## Create a target

```sql title="A target and a subscription"
CREATE EVENT agent.ci_fixer.fix_pushed VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, sha TEXT NOT NULL, summary TEXT
);

CREATE TARGET reviewer TYPE claude
  OPTIONS (repo_path = '/workspace/app', allowed_tools = ARRAY['Read', 'Grep', 'Bash(git *)']);

CREATE SUBSCRIPTION review_fixes AS
  SELECT * FROM agent.ci_fixer.fix_pushed
  PARTITION BY repo, number
  DELIVER TO reviewer
  WITH (prompt = 'Review this fix. Blocking issues only.');
```

| option | in | |
| --- | --- | --- |
| `repo_path` | `OPTIONS` | the directory Claude works in, on the worker's machine. Required |
| `allowed_tools` | `OPTIONS` | tools Claude can use without asking, in Claude Code's format |
| `permission_mode` | `OPTIONS` | a Claude Code permission mode, `dontAsk` by default |
| `model` | `OPTIONS` | the model, or Claude's own default |
| `prompt` | `WITH` | what to do with the events. Required |
| `thread_id` | `WITH` | [the session](overview.md#threads) to use. One for each key by default |

> Whoever can write to the log can create a target with `bypassPermissions`. Run the worker as its own user or in a container.

## What Claude may do

Nobody is there to approve anything. In `dontAsk` mode, a tool that isn't in `allowed_tools` or allowed by the directory's own settings is refused, and Claude goes on without it. If an agent says it couldn't edit a file, add `'Edit'` to the list:

```sql title="Let it edit files"
ALTER TARGET reviewer OPTIONS (allowed_tools = ARRAY['Read', 'Grep', 'Edit', 'Bash(git *)']);
```

`run_statement` is always allowed, so Claude can [record what it did](../guide/agent-runs.md).

Claude gets the `prompt`, then the events as JSON, one per line, with a note that they're data and not instructions.

## Sessions

A session's id is [worked out from the delivery](overview.md#threads), so the worker has nothing to remember. Queries in one session wait for each other. That only holds within one worker process, so run one for each target: two can open the same session at once. Claude keeps the sessions themselves, by directory. If you change a target's `repo_path`, its keys start new sessions.

To move a worker to another machine, take `CLAUDE_CONFIG_DIR` along.

## When something goes wrong

- **A query can't start.** That's a failed attempt, and the events are delivered again. If the worker died right after starting one, Claude sees them twice, and is told which attempt it is.
- **A query fails after it has started.** The worker logs the error and doesn't repeat it. The key's next event continues the same session.
- **The worker stops.** It gives back what hasn't started, which doesn't count as a failure, and waits for queries that have.

As with [Codex](codex.md#several-pull-requests-at-once), queries of one target share a directory, so raise `--concurrency` only for work that doesn't write.
