---
title: Pi
description: Run Pi on events, with a session for each key and a prompt for each delivery.
---

The Pi worker serves targets of type `pi`, using [Pi](https://pi.dev)'s SDK. Each key of a subscription gets a session, unless the subscription [names one](overview.md#threads), and each delivery is a prompt in it.

## Start the worker

```sh
pnpm --filter "@switchboard/pi..." install
pnpm --filter "@switchboard/pi..." build
node workers/pi/dist/src/main.js --url http://127.0.0.1:7922
```

It needs Node 22.19 or newer, and uses your Pi settings, and your login or API key.

| option | |
| --- | --- |
| `--url` | the Switchboard server. `SWITCHBOARD_URL` works too |
| `--target` | serve only this target. Repeat it for more. All `pi` targets by default |
| `--concurrency` | prompts at once for each subscription, 1 by default |

## Create a target

```sql title="A target and a subscription"
CREATE EVENT ci.check.failed VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, name TEXT NOT NULL
);

CREATE TARGET triager TYPE pi
  OPTIONS (repo_path = '/workspace/app', tools = ARRAY['read', 'grep', 'find', 'ls']);

CREATE SUBSCRIPTION triage_checks AS
  SELECT * FROM ci.check.failed
  PARTITION BY repo, number
  DELIVER TO triager
  WITH (prompt = 'Find out why the check failed.');
```

| option | in | |
| --- | --- | --- |
| `repo_path` | `OPTIONS` | the directory Pi works in, on the worker's machine. Required |
| `tools` | `OPTIONS` | the only tools Pi gets, by Pi's names for them. Its usual ones by default |
| `model` | `OPTIONS` | the model as Pi's `--model` takes it, such as `anthropic/claude-opus-4-5`, or your default in Pi |
| `prompt` | `WITH` | what to do with the events. Required |
| `thread_id` | `WITH` | [the session](overview.md#threads) to use. One for each key by default |

## What Pi may do

Pi has no sandbox and asks for no permission. With `bash`, which it has by default, it can do whatever the worker's user can.

> Whoever can write to the log can create a target. Run the worker as its own user or in a container.

`run_statement` is there whatever `tools` says, so Pi can [record what it did](../guide/agent-runs.md).

A repository's `.pi` directory can hold settings and extensions, which are code. Pi asks before it loads them, and nobody is there to answer, so the worker leaves them out unless you've trusted the directory in Pi yourself.

Pi gets the `prompt`, then the events as JSON, one per line, with a note that they're data and not instructions.

## Sessions

A session's id is [worked out from the delivery](overview.md#threads), so the worker has nothing to remember. Prompts in one session wait for each other. That only holds within one worker process, so run one for each target: two can open the same session at once. Pi keeps the sessions themselves, by directory. If you change a target's `repo_path`, its keys start new sessions.

To move a worker to another machine, take `PI_CODING_AGENT_DIR` along.

## When something goes wrong

- **A run can't start.** That's a failed attempt, and the events are delivered again. If the worker died right after starting one, Pi sees them twice, and is told which attempt it is.
- **A run fails after it has started.** The worker logs the error and doesn't repeat it. The key's next event continues the same session.
- **The worker stops.** It gives back what hasn't started, which doesn't count as a failure, and waits for runs that have.

As with [Codex](codex.md#several-pull-requests-at-once), prompts of one target share a directory, so raise `--concurrency` only for work that doesn't write.
