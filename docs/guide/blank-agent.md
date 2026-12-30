---
title: A blank agent
description: Deploy an agent with a log and no plan, and watch what it sets up for itself.
---

Most agents on Switchboard are given their events and subscriptions. This one starts with an empty log. It knows that it can define events, keep projections, and [subscribe itself](subscriptions.md) to what should wake it, and nothing says what for. You give it a first message and see what grows.

It's a [Managed Deep Agent](https://docs.langchain.com/langsmith/python/managed-deep-agents-quickstart) in [examples/blank-agent](../../examples/blank-agent/README.md), and the [LangGraph worker](../workers/langgraph.md) starts its runs.

## What it can do

| it has | and can't |
| --- | --- |
| Switchboard's `run_statement`, with [its run's token](../workers/langgraph.md#write-events-from-a-graph) when a delivery started it | create a target, or change where one points |
| the traces of its own runs | read another tracing project. Its tool refuses, since the deployment's key could |
| a sandbox with a shell, where `git` and `gh` read GitHub | see a token. The sandbox's proxy adds the one that reads |
| draft pull requests, if you switch them on | push to a branch that isn't `agent/…`, force a push, merge or comment |

It gets Switchboard's SQL guide from the server itself. The rest of what it's told is in [instructions.md](../../examples/blank-agent/instructions.md).

> It can change anything in the log that anyone defined. Give it a Switchboard of its own.

## Run it

You need [uv](https://docs.astral.sh/uv/), a LangSmith account and an Anthropic API key.

1. **Put Switchboard where the deployment can reach it.** It has no login, so put a proxy in front of its `/mcp` that asks for `Authorization: Bearer <token>`, and passes `Switchboard-Token` on. In a LangSmith sandbox, the agent asks for the [service URL](https://docs.langchain.com/langsmith/sandbox-service-urls) and its token itself, and renews it.
2. **Fill in the settings.** In `examples/blank-agent`, copy `.env.example` to `.env`. Set `SWITCHBOARD_SANDBOX` to the sandbox's name, or `SWITCHBOARD_URL` to an address.
3. **Deploy it:**

   ```sh
   uvx --from managed-deepagents==0.11.7 mda deploy
   ```

4. **Give it its two tokens**, each from a file that you delete afterwards. They're the one your proxy asks for, and a [fine-grained GitHub token](https://github.com/settings/personal-access-tokens) that can only read the repos you choose:

   ```sh
   uvx --from managed-deepagents==0.11.7 mda connections create blank-agent-switchboard --secret-from-file switchboard.txt
   uvx --from managed-deepagents==0.11.7 mda connections create blank-agent-github --secret-from-file github.txt
   ```

5. **Start the worker** next to Switchboard, with a LangSmith API key that can start runs:

   ```sh
   LANGSMITH_API_KEY=… uv run --package switchboard-langgraph switchboard-langgraph --target agent --concurrency 2
   ```

6. **Create the target**, with your deployment's address. It's called `agent`, which is the name the agent knows:

   ```sql title="Where its subscriptions deliver"
   CREATE TARGET agent TYPE langgraph
     OPTIONS (deployment_url = 'https://blank-agent.example.com', assistant = 'blank-agent');
   ```

Then open the deployment in LangSmith's Studio and say something to it. From there on, a run starts when you write to it again, or when a subscription it made gets an event.

### Let it open pull requests

Create a third connection, `blank-agent-github-write`, with a token that can also push and open pull requests. Then set `GITHUB_WRITES_FOR` in `.env` to your LangSmith user's id, and deploy again. Only runs that your API key started can use it, so give the worker that key.

The token stays outside the sandbox. The agent commits there, and its tool takes the commits and pushes them to an `agent/…` branch.

## Watch it

```sql title="What it has set up"
SHOW EVENTS;
SHOW PROJECTIONS;
SELECT name, query, partition_by FROM system.subscriptions WHERE deliver_to = 'agent';
```

```sql title="What it wrote last, and in response to what"
SELECT _position, _event, _in_response_to, data
FROM log
WHERE _appended_by = 'agent'
ORDER BY _position DESC
LIMIT 50;
```

Its runs are in the deployment's tracing project. A run that fails isn't started again, so look there when it goes quiet.

## Stop it

This ends its runs, those that wait included, and drops every subscription that delivers to it:

```sh
LANGSMITH_API_KEY=… DEPLOYMENT_URL=https://blank-agent.example.com SWITCHBOARD_URL=http://127.0.0.1:7922 \
  uv run --all-packages examples/blank-agent/stop.py
```

It prints the subscriptions it drops. The events and projections stay. After that, only a message from you starts it.

Until you do that, these hold it back:

- **A run ends after 100 model calls**, `MODEL_CALLS` in `agent.py`. It has no subagents, whose calls wouldn't count.
- **Two runs go on at once**, `N_JOBS_PER_WORKER` in `.env`. That's for each replica, and a Serverless deployment has one. The others wait.

Nothing limits how many runs it starts in a day. It can subscribe to a schedule, or to an event that it writes itself, so look at it now and then, and set a spend limit on the Anthropic key.

## Next

- [Agent runs](agent-runs.md) has what a run can do in the log.
- [The LangGraph worker](../workers/langgraph.md) says how deliveries become runs.
