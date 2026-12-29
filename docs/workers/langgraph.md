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
| `--api-keys` | a JSON file of API keys, by deployment URL. `SWITCHBOARD_LANGGRAPH_KEYS` works too |
| `--concurrency` | deliveries at once for each subscription, 10 by default |

If the deployment needs a key, put it in the file:

```json title="keys.json"
{ "https://triage.example.com": "your-api-key" }
```

The worker doesn't use a key from the environment. Whoever can write to the log can name any URL in a target, so each key is sent only to its own deployment.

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
| `thread_id` | `WITH` | [the thread](overview.md#threads) to run on. One for each key by default |

## Shape the input

`input_map` is JSON in the shape your graph takes. These strings are filled in, and the rest is passed on as it is:

| | becomes |
| --- | --- |
| `"$title"` | the `title` column of the delivery's newest event. Any column works, `_id` and `_position` included |
| `"$*"` | every event of the delivery, as a list |

A placeholder has to be the whole string: `"PR: $title"` stays as it is. Without an `input_map`, the input is `{"events": [...]}`.

With `COALESCE AFTER`, a delivery can hold several events, and `"$title"` sees only the last one. Use `"$*"` there.

## How runs behave

- **Runs on one thread queue.** A run that something else started finishes first.
- **A delivery is done once the deployment has the run.** The worker doesn't wait for it to end, and the key's next event queues another one behind it. A run that fails is the deployment's to recover, and isn't delivered again.
- **An interrupt isn't resumed.** When the graph stops at `interrupt()`, the key's next event starts a new run on that thread.
- **A redelivery doesn't repeat a run.** If a worker dies before it can say that a run was created, the events come again. The worker finds the run that has them, and starts one only for events that no run was given.
- **An outage doesn't use up attempts right away.** If the deployment can't be reached, the worker keeps trying for five minutes first.
- **Stopping the worker doesn't stop its runs.** Several workers can serve one target.

## Write events from a graph

The worker doesn't give the graph a way to write to the log. To let one of its tools do that, connect to the server's MCP endpoint from the graph, with a `Switchboard-Caller` header that names it. Have it pass the `_id` of the event it's working on to `IN RESPONSE TO`, because that isn't filled in here.
