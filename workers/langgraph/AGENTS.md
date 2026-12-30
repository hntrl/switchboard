# LangGraph worker

Delivers subscriptions to targets of type `langgraph`. It speaks the worker protocol through
sdks/python and the deployment's API through `langgraph-sdk`. It never parses SQL or touches
Postgres.

## How a delivery maps

| Switchboard | LangGraph |
| --- | --- |
| a target | a `deployment_url`, and an `assistant` on it: a graph's name or an assistant's id |
| the SDK's `thread_id(lease)`, from the option `thread_id` or else the key | the thread with that id, created if missing |
| a delivery | a run with `multitask_strategy: "enqueue"`, so it waits for the thread's other runs |
| the deployment has created the run | ack. The worker doesn't wait for the run or look at how it ends |
| the deployment refuses it | a failed attempt, with its answer |

- **A redelivery doesn't start a second run.** Each run's metadata says which positions it was
  given (`switchboard_positions`). The worker looks for those first, and starts
  one only for the events no run was given, however those runs ended.
- **An interrupt isn't resumed.** The key's next event starts a new run on that thread.
- **An outage isn't a failed attempt.** Unreachable, 429 and 5xx are retried for five minutes
  before they count as one. Any other refusal, such as an unknown assistant, counts right away.
- **The API key is `LANGSMITH_API_KEY`**, which `langgraph-sdk` reads by itself. Every target's
  `deployment_url` is sent it, and anyone who can write to the log can create a target.

`input_map` is a template of the graph's input: `"$*"` is every event of the delivery, `"$name"`
is a column of the newest one, and anything else is itself. Without it, the input is
`{"events": [...]}`.

## Tests

```sh
cargo xtask sdks langgraph      # from the repo root
```

tests/deployment.py stands in for a deployment, answering as a recorded one does. To check it
against the real thing, run the same suite on `langgraph dev`, which it starts for itself:

```sh
SWITCHBOARD_LIVE=1 uv run --all-packages --group live pytest workers/langgraph
```
