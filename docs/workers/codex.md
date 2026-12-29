---
title: Codex
description: Run Codex on events, with a thread for each key and a turn for each delivery.
---

The Codex worker serves targets of type `codex`. Each key of a subscription gets a Codex thread, unless the subscription [names one](overview.md#threads), and each delivery is a turn on it.

## Start the worker

```sh
pnpm --filter "@switchboard/codex..." install
pnpm --filter "@switchboard/codex..." build
node workers/codex/dist/src/main.js --url http://127.0.0.1:7922
```

It needs Node 20 or newer, and uses your Codex login or API key.

| option | |
| --- | --- |
| `--url` | the Switchboard server. `SWITCHBOARD_URL` works too |
| `--target` | serve only this target. Repeat it for more. All `codex` targets by default |
| `--state` | where it remembers each thread's id in Codex, `~/.switchboard/codex` by default. Use one directory per server |
| `--concurrency` | turns at once for each subscription, 1 by default |

## Create a target

```sql title="A target and a subscription"
CREATE EVENT ci.check.failed VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, name TEXT NOT NULL
);

CREATE TARGET ci_fixer TYPE codex
  OPTIONS (repo_path = '/workspace/app', sandbox = 'workspace-write');

CREATE SUBSCRIPTION fix_checks AS
  SELECT * FROM ci.check.failed
  PARTITION BY repo, number
  DELIVER TO ci_fixer
  WITH (prompt = 'Fix the failed check and push.');
```

| option | in | |
| --- | --- | --- |
| `repo_path` | `OPTIONS` | the directory Codex works in, on the worker's machine. Required |
| `sandbox` | `OPTIONS` | `read-only`, `workspace-write` (the default) or `danger-full-access` |
| `model` | `OPTIONS` | the model, or Codex's own default |
| `prompt` | `WITH` | what to do with the events. Required |
| `thread_id` | `WITH` | [the thread](overview.md#threads) to use. One for each key by default |

> Whoever can write to the log can create a target with `danger-full-access`. Run the worker as its own user or in a container.

## What Codex gets

The `prompt`, then the events as JSON, one per line, with a note that they're data and not instructions. It also gets `run_statement`, so it can [record what it did](../guide/agent-runs.md).

Nobody is there to approve anything, so the approval policy is `never`: what the sandbox refuses, fails. In `workspace-write`, Codex has no network access unless your Codex configuration allows it, and a `git push` needs that.

## Several pull requests at once

Every turn of a target works in the same directory, which is why the worker takes one at a time. With a higher `--concurrency`, turns for different keys would change the same files. Raise it only for work that doesn't write, or have the prompt tell Codex to use a separate Git worktree.

## Threads

Codex picks the id of a new thread, so the worker keeps a file in `--state` for each thread, with Codex's id in it. That means `thread_id` can't name a thread that Codex already had.

Turns on one thread wait for each other, whichever subscription they come from. That only holds within one worker process, so run one for each target: two can open the same thread at once.

## When something goes wrong

- **A turn can't start.** That's a failed attempt, and the events are delivered again. If the worker died right after starting one, Codex sees them twice, and is told which attempt it is.
- **A turn fails after it has started.** The worker logs the error and doesn't repeat it. The key's next event continues on the same thread.
- **The worker stops.** It gives back what hasn't started, which doesn't count as a failure, and waits for turns that have.
- **Every attempt says "no rollout found".** The worker knows the thread, but Codex no longer has it. Delete that thread's file in `--state` and resume the key.

To move a worker to another machine, take both `--state` and `CODEX_HOME` along.
