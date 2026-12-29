# LangGraph worker

Delivers subscriptions to targets of type `langgraph`. It speaks the worker protocol through
sdks/python and the deployment's API through `langgraph-sdk`. It never parses SQL or touches
Postgres.

## How a delivery maps

| Switchboard | LangGraph |
| --- | --- |
| a target | a `deployment_url`, and an `assistant` on it: a graph's name or an assistant's id |
| a key of a subscription | a thread, `uuid5(uuid5(NAMESPACE_URL, "switchboard:<origin>"), key)`, created if missing. The origin is the subscription, or the one whose run made it with `DELIVER TO CURRENT` |
| a delivery | a run with `multitask_strategy: "enqueue"`, so it waits for a run someone else started |
| the run succeeds | ack |
| the run ends any other way | a failed attempt, with the run's id and the thread's error |
| the lease ends | the worker stops waiting. The run goes on |

- **A redelivery doesn't start a second run.** Each run's metadata says which positions it was
  given (`switchboard_positions`). The worker looks for those first, waits for a run that's still
  going, and starts one only for the events no run has succeeded on.
- **An interrupt is a success.** A graph that stops at `interrupt()` ends its run with status
  `success`, so the key moves on. The key's next event starts a new run on that thread.
- **An outage isn't a failed attempt.** Unreachable, 429 and 5xx are retried for five minutes
  before they count as one. Any other refusal, such as an unknown assistant, counts right away.
- **API keys are configured by URL**, never read from the environment: anyone who can write a
  target can name a URL.

`input_map` is a template of the graph's input: `"$*"` is every event of the delivery, `"$name"`
is a column of the newest one, and anything else is itself. Without it, the input is
`{"events": [...]}`.

## Tests

```sh
cargo xtask sdks langgraph      # from the repo root, with SWITCHBOARD_DATABASE_URL set
```

tests/deployment.py stands in for a deployment, answering as a recorded one does. To check it
against the real thing, run the same suite on `langgraph dev`, which it starts for itself:

```sh
target/python/bin/pip install 'langgraph-cli[inmem]'
SWITCHBOARD_LIVE=1 target/python/bin/pytest workers/langgraph
```
