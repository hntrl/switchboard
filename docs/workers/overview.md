---
title: Workers
description: How events reach Codex, Claude, Pi and LangGraph, and how to run the worker for each.
---

The server never calls an agent. A worker does: it connects to the server, takes events from the subscriptions it serves, and runs an agent on them. Workers hold the agents' credentials, so the server doesn't have to.

Switchboard comes with four:

| worker | target type | a thread is | a delivery is |
| --- | --- | --- | --- |
| [Codex](codex.md) | `codex` | a Codex thread | a turn |
| [Claude](claude.md) | `claude` | a Claude session | a query |
| [Pi](pi.md) | `pi` | a Pi session | a prompt |
| [LangGraph](langgraph.md) | `langgraph` | a thread on a deployment | a run |

## Run one

None of them are published yet, so build them from the repo. Codex and Claude need Node 20 or newer, and Pi needs 22.19. They use the login or API key of whoever runs the worker:

```sh title="Codex"
pnpm --filter "@switchboard/codex..." install
pnpm --filter "@switchboard/codex..." build
node workers/codex/dist/src/main.js --url http://127.0.0.1:7922
```

```sh title="Claude"
pnpm --filter "@switchboard/claude..." install
pnpm --filter "@switchboard/claude..." build
node workers/claude/dist/src/main.js --url http://127.0.0.1:7922
```

```sh title="Pi"
pnpm --filter "@switchboard/pi..." install
pnpm --filter "@switchboard/pi..." build
node workers/pi/dist/src/main.js --url http://127.0.0.1:7922
```

LangGraph needs [uv](https://docs.astral.sh/uv/) and Python 3.11 or newer:

```sh title="LangGraph"
uv run --package switchboard-langgraph switchboard-langgraph --url http://127.0.0.1:7922
```

A worker creates its target type when it connects, and serves every target of that type. `--target` limits it to the ones you name.

> Anyone who can write to the log can create a target, which picks the directory and what the agent may do there. Give a Codex, Claude or Pi worker its own user or container. Pi has no sandbox and asks for no permission, so what you run it in is its only limit.

## Give it work

A target is where the work happens, and a subscription says which events go there:

```sql title="A target and a subscription"
CREATE EVENT ci.check.failed VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, name TEXT NOT NULL
);

CREATE TARGET ci_fixer TYPE codex OPTIONS (repo_path = '/workspace/app');

CREATE SUBSCRIPTION fix_checks AS
  SELECT * FROM ci.check.failed
  PARTITION BY repo, number
  DELIVER TO ci_fixer
  WITH (prompt = 'Fix the failed check and push.');
```

`SHOW TARGET TYPES` lists the options each type takes. `OPTIONS` belong to the target, and `WITH` to the subscription.

## Threads

All four types have the option `thread_id`, for the thread or session that a delivery goes to. It's text, or a column of the event, as in `WITH (thread_id = thread)`:

| `thread_id` | the thread |
| --- | --- |
| a UUID | the one with that id |
| other text, such as `'daily-triage'` | one that every subscription with that text shares. The worker makes a UUID from it |
| not set, or NULL in the event | the key's own |

The worker creates a thread that doesn't exist. Deliveries to one thread run one at a time, as long as one worker process takes them. For LangGraph that's true of any number.

## What happens to a delivery

1. The worker takes a key's next event, or a batch of them with `COALESCE AFTER`. The key is leased, so nobody else gets it.
2. It finds the delivery's thread, or creates it, and gives the agent the events. Each key has its own thread, unless the subscription [names one](#threads).
3. Codex, Claude and Pi get `run_statement` for that run, and what they insert names the events they were given. A LangGraph run gets the token for it, and the graph [connects to the server itself](langgraph.md#write-events-from-a-graph).
4. Once the harness has started the run, the worker acks the delivery and the key moves on. If the run can't be started, that's a failed attempt, and the same events are delivered again after a wait: 1 second, then 2, then 4, up to a minute, or what your [`RETRY AFTER`](../reference/sql/subscriptions.md#create-subscription) says.
5. After five failed attempts, or your `MAX ATTEMPTS`, the key parks. `RESUME KEY` tries again and `SKIP EVENT` moves past the event.

A run that fails after it has started is [the harness's to recover](../guide/agent-runs.md#when-a-run-fails), and isn't delivered again.

If the worker dies before the ack, the lease runs out and the events are delivered again, even if a run had just started on them. An agent can see the same event twice, so record anything that must happen once as an event with a `UNIQUE` constraint first.

## See what's going on

```sql title="Backlog and stuck keys"
SHOW TARGETS;

SELECT subscription, key, lag, attempts, status
FROM system.keys
WHERE status = 'parked' OR lag > 0;
```

`workers_online` in `SHOW TARGETS` counts the workers that asked for work in the last minute. A target with none of them only builds up a `backlog`.

## Write your own

The TypeScript and Python SDKs do the leasing, so a worker for something else is one function. [Write a worker](custom.md) builds one.
