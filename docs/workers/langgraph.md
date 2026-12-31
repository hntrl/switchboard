---
title: LangGraph
description: Run an assistant on a LangGraph deployment, with a thread for each key and a run for each delivery.
---

The LangGraph worker serves targets of type `langgraph`. Each key of a subscription gets a thread on your deployment, unless the subscription [names one](overview.md#threads), and each delivery is a run on it. The graph runs on the deployment, so the worker itself is light.

## Start the worker

You need [uv](https://docs.astral.sh/uv/) and Python 3.11 or newer:

```sh
uv run --package switchboard-langgraph switchboard-langgraph --url http://127.0.0.1:7922
```

| option | |
| --- | --- |
| `--url` | the Switchboard server. `SWITCHBOARD_URL` works too |
| `--target` | serve only this target. Repeat it for more. All `langgraph` targets by default |
| `--concurrency` | runs at once for each subscription, 100 by default. Runs waiting in the deployment's queue count |

If your deployment needs an API key, set `LANGSMITH_API_KEY` where the worker runs. For a login of its own, set `DEPLOYMENT_HEADERS` to the headers that it asks for, as a JSON object: `{"Authorization": "Bearer …"}`.

> Both are sent to the `deployment_url` of every target the worker serves, and whoever can write to the log can create a target with any URL. So treat them as shared with everyone who can write there.

## Create a target

```sql title="A target and a subscription"
CREATE EVENT code.pr.opened VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, title TEXT NOT NULL
);

CREATE TARGET triage TYPE langgraph
  OPTIONS (deployment_url = 'http://127.0.0.1:2024', assistant = 'triage');

CREATE SUBSCRIPTION triage_prs AS
  SELECT * FROM code.pr.opened
  PARTITION BY repo, number
  DELIVER TO triage
  WITH (input_map = '{"messages": [{"role": "user", "content": "$title"}]}');
```

| option | in | |
| --- | --- | --- |
| `deployment_url` | `OPTIONS` | where the deployment is. `langgraph dev` is at `http://127.0.0.1:2024`. Required |
| `assistant` | `OPTIONS` | a graph's name or an assistant's id. Required |
| `input_map` | `WITH` | the run's input, as a template |
| `context` | `WITH` | [the run's context](#set-the-context), as a template |
| `thread_id` | `WITH` | [the thread](overview.md#threads) to run on. One for each key by default |

## Shape the input

`input_map` is JSON in the shape your graph takes. These strings are filled in, and the rest is passed on as it is:

| | becomes |
| --- | --- |
| `"$title"` | the `title` column of the delivery's newest event. Any column works, `_id` and `_position` included |
| `"$*"` | every event of the delivery, as a list |

A placeholder has to be the whole string: `"PR: $title"` stays as it is. Without an `input_map`, the input is `{"events": [...]}`.

With `COALESCE AFTER`, a delivery can hold several events, and `"$title"` sees only the last one. Use `"$*"` there.

### Set the context

`context` is filled in the same way, and has to be an object. It's for what your graph's `context_schema` takes, such as a model:

```sql title="A subscription that chooses a model"
CREATE SUBSCRIPTION triage_carefully AS
  SELECT * FROM code.pr.opened WHERE title LIKE '%security%'
  PARTITION BY repo, number
  DELIVER TO triage
  WITH (context = '{"model": "openai:gpt-5"}');
```

It goes to that run only, and the thread's other runs don't see it. The worker adds [its token](#write-events-from-a-graph).

## How runs behave

- **Runs on one thread queue.** A run that something else started finishes first.
- **A delivery is done once the deployment has the run.** The key's next event queues another one behind it. The worker checks on the run until it ends, but only to keep its [token](#write-events-from-a-graph) working. A run that fails is the deployment's to recover, and isn't delivered again.
- **An interrupt isn't resumed.** When the graph stops at `interrupt()`, the key's next event starts a new run on that thread.
- **A redelivery doesn't repeat a run.** If a worker dies before it can say that a run was created, the events come again. The worker finds the run that has them, and starts one only for events that no run was given.
- **An outage doesn't use up attempts right away.** If the deployment can't be reached, the worker keeps trying for five minutes first.
- **Stopping the worker doesn't stop its runs.** It waits for them to end first. A second signal stops it at once, and the runs go on without a working token. Several workers can serve one target.

## Write events from a graph

Each run's context has a token for [`run_statement`](../reference/run-statement.md), as `__switchboard_token__`. Declare it in the graph's `context_schema`, and send it in a `Switchboard-Token` header from the graph's own MCP client:

```py title="A tool that writes to the log"
from dataclasses import dataclass

from httpx2 import AsyncClient
from langchain.agents import create_agent
from langchain.tools import ToolRuntime, tool
from mcp import Client
from mcp.client.streamable_http import streamable_http_client


@dataclass
class Context:
    __switchboard_token__: str | None = None


@tool
async def run_statement(sql: str, runtime: ToolRuntime[Context]) -> str:
    """Run Switchboard statements."""
    token = runtime.context.__switchboard_token__
    headers = {"Switchboard-Token": token} if token else {}
    async with AsyncClient(headers=headers) as http:
        async with Client(
            streamable_http_client("http://127.0.0.1:7922/mcp", http_client=http)
        ) as switchboard:
            result = await switchboard.call_tool("run_statement", {"sql": sql})
    return result.content[0].text


agent = create_agent("openai:gpt-5", [run_statement], context_schema=Context)
```

What the graph inserts then names the events it was given in `_in_response_to`, and `DELIVER TO CURRENT` [comes back to its thread](../guide/agent-runs.md#come-back-to-the-same-session). The URL has to be one the deployment can reach. In other nodes, the token is in `runtime.context` too.

The token works until the run ends, also while it waits in the deployment's queue. If the worker dies, it runs out within a minute and the run's calls are refused.

> LangGraph keeps the token out of checkpoints and traces, because its name starts with `__`. It does store it with the run and in the thread's `config`, so whoever can read those from the deployment can write as that run until it ends.
