---
title: Live agent cards
description: Record when your deep agents start and finish, and show the running ones on a web page.
---

This page puts a card on a web page for each agent that's running. A middleware for [deepagents](https://github.com/langchain-ai/deepagents) records each start and finish, a projection turns those events into one row per run, and the page follows the projection.

## Define the events

```sql title="One event when a run starts, one when it ends"
CREATE EVENT agent.deepagents.run_started VERSION 1 (
  run_id TEXT NOT NULL,
  agent TEXT NOT NULL,
  parent_run_id TEXT
) DESCRIPTION 'A deep agent, or one of its subagents, started a run.';

CREATE EVENT agent.deepagents.run_finished VERSION 1 (
  run_id TEXT NOT NULL,
  agent TEXT NOT NULL,
  parent_run_id TEXT,
  status TEXT NOT NULL CHECK (status IN ('succeeded', 'failed'))
) DESCRIPTION 'A run of a deep agent, or of one of its subagents, ended.';
```

```sql title="A row for each run"
CREATE PROJECTION agent_runs AS
  SELECT run_id,
         latest_by_position(agent) AS agent,
         latest_by_position(parent_run_id) AS parent_run_id,
         coalesce(latest_by_position(data ->> 'status'), 'running') AS status,
         min(_recorded_at) AS started_at,
         max(CASE _event WHEN 'agent.deepagents.run_finished' THEN _recorded_at END) AS finished_at
  FROM agent.deepagents.run_started, agent.deepagents.run_finished
  GROUP BY run_id;
```

## Add the middleware

It's one file, [middleware.py](../../examples/live-agents/middleware.py), on top of the [Python SDK](../workers/python-sdk.md). Copy it next to your agent, and give it to the top-level one, first in the list:

```py
from deepagents import create_deep_agent
from middleware import SwitchboardMiddleware

agent = create_deep_agent(
    model,
    name="release-notes",
    middleware=[SwitchboardMiddleware("http://127.0.0.1:7922")],
)
```

- **Subagents are recorded for you.** Each `task` call is a run of its own, with its parent's `run_id` in `parent_run_id`. That goes one level deep: a subagent's own subagents aren't recorded.
- **A resumed run is the same run.** If the agent stops for a person and has a checkpointer, it's `running` until someone resumes it and it finishes.
- **A run that failed can still succeed.** If you retry it on its thread, or a middleware listed before this one retries the call that failed, the row says `failed` until the run succeeds.
- **The agent doesn't depend on Switchboard.** If the server can't be reached, the middleware logs a warning and the agent goes on. It waits at most five seconds for each event.

## Ask what's running

```sql title="How many agents are running?"
SELECT count(*) AS running FROM agent_runs WHERE status = 'running';
```

```sql title="Which ones, and since when?"
SELECT agent, parent_run_id, started_at FROM agent_runs
WHERE status = 'running'
ORDER BY started_at;
```

To show that on a page, [follow the query](projections.md#show-it-on-a-web-page) with the TypeScript SDK. Nothing polls, and the page needs no backend of its own.

## Run the example

[examples/live-agents](../../examples/live-agents/README.md) has the whole thing: the SQL, a page of cards, and a script that starts a few agents. Their model is a script too, so you don't need a key. From a checkout, as in [Getting started](getting-started.md), start the server and let the page read it:

```sh
cargo run -p switchboard-server -- --allow-origin http://localhost:5173
```

Then start the page, and open http://localhost:5173:

```sh
pnpm install --filter "@switchboard/live-agents..."
pnpm --filter @switchboard/sdk build
pnpm --filter @switchboard/live-agents dev
```

And start some agents:

```sh
uv run --all-packages examples/live-agents/agents.py
```

## A card that never leaves

> If an agent's process is killed, nothing records that its run ended, so the run stays `running`.

The same goes for a run that ends outside a model or tool call, such as one that hits its recursion limit. A projection can't use the clock, so it can't time a run out. The page shows how long each run has been going, which makes one that's stuck easy to spot. To clear it, record the end yourself, with its `run_id`:

```sql title="Say that a run is over"
INSERT INTO agent.deepagents.run_finished (run_id, agent, status)
VALUES ('0b9e6a52-6f0e-4c53-9a53-2f6c0f0f6a11', 'release-notes', 'failed');
```
