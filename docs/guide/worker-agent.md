---
title: A worker agent
description: Deploy an agent with a log and no plan, and watch what it sets up for itself.
---

Most agents on Switchboard are given their events and subscriptions. This one starts with an empty log. It knows that it can define events, keep projections, and [subscribe itself](subscriptions.md) to what should wake it, and nothing says what for. You give it a first message and see what grows.

This page always says "worker agent". A [worker](../workers/overview.md) is something else: a process that takes deliveries to an agent.

It's a [Managed Deep Agent](https://docs.langchain.com/langsmith/python/managed-deep-agents-quickstart) in [examples/worker-agent](../../examples/worker-agent/README.md), and the [LangGraph worker](../workers/langgraph.md) starts its runs.

## What it can do

| it has | and can't |
| --- | --- |
| Switchboard's `run_statement`, with [its run's token](../workers/langgraph.md#write-events-from-a-graph) when a delivery started it | create a target, or change where one points |
| the [LangSmith CLI](https://github.com/langchain-ai/langsmith-cli) in a sandbox with a shell, to read its traces | change a trace. It can read those of the whole workspace |
| [the repos you list](#let-it-read-github): it reads their API, and clones them in the sandbox | read another repo with your token, or see the token |
| draft pull requests in those repos, if you switch them on | push to a branch that exists or isn't `agent/…`, merge or comment |
| `report_issue`, to say that something is in its way | get an answer. [You read it in the log](#watch-it) |

It learns the SQL from [the `switchboard` skill](../../skills/switchboard/SKILL.md). The rest of what it's told is in [instructions.md](../../examples/worker-agent/instructions.md).

> It can change anything in the log that anyone defined. Give it a Switchboard of its own.

## Run it

You need [uv](https://docs.astral.sh/uv/), and a LangSmith account with the [LLM Gateway](https://docs.langchain.com/langsmith/llm-gateway-admin-setup) set up. It calls the models, with the providers' keys that your workspace has there.

1. **Put Switchboard where the deployment can reach it.** It has no login, so put a proxy in front of its `/mcp` that asks for `Authorization: Bearer <token>`, and passes `Switchboard-Token` on. In a LangSmith sandbox, the agent asks for the [service URL](https://docs.langchain.com/langsmith/sandbox-service-urls) and its token itself, and renews it.
2. **Fill in the settings.** In `examples/worker-agent`, copy `.env.example` to `.env`. Set `SWITCHBOARD_SANDBOX` to the sandbox's name, or `SWITCHBOARD_URL` to an address. `DEFAULT_MODEL` is [the model](#choose-the-model). `MDA_INGRESS_SECRET` is a random string, such as what `openssl rand -hex 32` prints. [Only who has it can start runs](#who-can-start-it).
3. **Deploy it:**

   ```sh
   uvx --from managed-deepagents==0.11.7 mda deploy
   ```

4. **Give it its two keys**, each from a file that you delete afterwards. They're the token your proxy asks for, and a LangSmith [service key](https://docs.langchain.com/langsmith/create-account-api-key) with the role Workspace Viewer, which reads the traces:

   ```sh
   uvx --from managed-deepagents==0.11.7 mda connections create worker-agent-switchboard --secret-from-file switchboard.txt
   uvx --from managed-deepagents==0.11.7 mda connections create worker-agent-langsmith --secret-from-file langsmith.txt
   ```

   It needs both: without the LangSmith key, its sandbox can't be used. Don't give it the deployment's own key or yours, since those can run commands in other sandboxes. The sandbox's [proxy](https://docs.langchain.com/langsmith/sandbox-auth-proxy) adds the key to requests to LangSmith's API, so the agent never sees it.

   If you have custom roles, a narrower one is enough: `projects:read`, `runs:read`, `runs:read-inputs` and `runs:read-outputs`.

5. **Start the worker** next to Switchboard, with the headers that let it start runs:

   ```sh
   export DEPLOYMENT_HEADERS='{"x-mda-ingress-secret": "…", "x-mda-user-id": "switchboard"}'
   uv run --package switchboard-langgraph switchboard-langgraph --target agent --concurrency 2
   ```

6. **Create the target**, with your deployment's address. It's called `agent`, which is the name the agent knows:

   ```sql title="Where its subscriptions deliver"
   CREATE TARGET agent TYPE langgraph
     OPTIONS (deployment_url = 'https://worker-agent.example.com', assistant = 'worker-agent');
   ```

Then write to it, through the log. Each message is a run on the same thread, and only the last statement is needed for the next one:

```sql title="Say something to it"
CREATE EVENT person.worker.message_sent VERSION 1 (body TEXT NOT NULL);

CREATE SUBSCRIPTION messages AS
  SELECT * FROM person.worker.message_sent
  DELIVER TO agent
  WITH (input_map = '{"messages": [{"role": "user", "content": "$body"}]}');

INSERT INTO person.worker.message_sent (body) VALUES ('Look around.');
```

From there on, a run starts when you write to it again, or when a subscription it made gets an event.

### Who can start it

Only who sends `MDA_INGRESS_SECRET`, which is the worker. A LangSmith key isn't enough, and LangSmith's Studio doesn't get in either, so you watch it in the traces. The requests that read or cancel its runs need the secret too.

You can start a run without Switchboard. Keep `x-mda-user-id` as it is, since a thread belongs to the user that made it:

```sh
curl https://worker-agent.example.com/runs \
  -H "x-mda-ingress-secret: $MDA_INGRESS_SECRET" -H "x-mda-user-id: switchboard" \
  -H "Content-Type: application/json" \
  -d '{"assistant_id": "worker-agent", "input": {"messages": [{"role": "user", "content": "Look around."}]}}'
```

> Anyone who can write to the log can start it too, by adding an event that it subscribed to. And the deployment's own LangSmith key works like the secret, if it's sent with an `x-mda-user-id`.

### Choose the model

A run's context can name its model, as `langsmith:<provider>/<model>`. From code, with the same headers:

```py title="A run with a model of its own"
client = get_client(url=url, headers=headers)
await client.runs.create(
    thread_id,
    "worker-agent",
    input={"messages": [{"role": "user", "content": "Look around."}]},
    context={"model": "langsmith:openai/gpt-5.5"},
)
```

A subscription does it with [`context`](../workers/langgraph.md#set-the-context), and so does the agent in the ones it makes:

```sql title="A subscription with a model of its own"
CREATE SUBSCRIPTION morning AS
  SELECT * FROM CRON('0 9 * * *')
  DELIVER TO agent
  WITH (
    input_map = '{"messages": [{"role": "user", "content": "Good morning."}]}',
    context = '{"model": "langsmith:openai/gpt-5.5"}'
  );
```

It's for that run only. The next one on the thread has the default again, which is `DEFAULT_MODEL`. A model with any other kind of name fails the run, since it would need a provider's own key.

**You need no key but LangSmith's.** The deployment gets one of its own, and calls the gateway with it. That takes the permission `gateway:invoke`. If the gateway answers 401 or 403, create a key that has it, and set `LANGSMITH_GATEWAY_API_KEY` in `.env`.

> The gateway leaves out Claude's thinking blocks, so Claude doesn't see what it thought before its last tool call.

### Let it read GitHub

List the repos in `.env`, as in `GITHUB_REPOS=owner/name,owner/another`. Put a [GitHub token](https://github.com/settings/personal-access-tokens) that can read them in a file, and deploy again:

```sh
uvx --from managed-deepagents==0.11.7 mda connections create worker-agent-github --secret-from-file github.txt
uvx --from managed-deepagents==0.11.7 mda deploy
```

The token may be one that can write, since these are the only two places it goes:

- **`read_github`**, a tool that runs outside the sandbox. It only sends a `GET`, and only to `/repos/<a listed repo>/…` and `/rate_limit` of the REST API. Search and GraphQL reach every repo the token does, so it has neither.
- **`git clone` and `git fetch`** of a listed repo, in the sandbox. A rule of its [proxy](https://docs.langchain.com/langsmith/sandbox-auth-proxy) adds the token on the paths that those use. A push needs another path, which gets no token, so GitHub refuses it.

Anything else in the sandbox, like `curl`, reaches GitHub without a token. `gh` isn't there, as it needs one.

### Let it open pull requests

This is the one thing it can change. Give the token permission to push and to open pull requests, set `GITHUB_WRITES=true` in `.env`, and deploy again. `GIT_NAME` and `GIT_EMAIL` say who its commits are by.

> Anyone who can start a run, or cause an event that a subscription delivers to the agent, can then have it open draft pull requests with that token.

The agent commits in the sandbox. Its tool, outside of it, takes the commits, pushes them to a new `agent/…` branch of a listed repo, and opens a draft.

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

Its runs are in the deployment's tracing project. A run that fails isn't started again, so look there when it goes quiet. What it said with `report_issue` is in the log, with the thread and the run to look for:

```sql title="What's in its way"
SELECT _recorded_at, data ->> 'description' AS description,
  data ->> 'thread_id' AS thread_id, data ->> 'run_id' AS run_id
FROM log
WHERE _event = 'agent.worker.issue_reported'
ORDER BY _position DESC;
```

If Switchboard couldn't be reached, the report is only in the trace, as a call of that tool.

## Stop it

This ends its runs, those that wait included, and drops every subscription that delivers to it, yours included. It takes the same `DEPLOYMENT_HEADERS` as the worker:

```sh
DEPLOYMENT_URL=https://worker-agent.example.com SWITCHBOARD_URL=http://127.0.0.1:7922 \
  uv run --all-packages examples/worker-agent/stop.py
```

It prints the subscriptions it drops. The events and projections stay. After that, only a request with the secret starts it.

Until you do that, these hold it back:

- **A run ends after 100 model calls**, `MODEL_CALLS` in `agent.py`. It has no subagents, whose calls wouldn't count.
- **Two runs go on at once**, `N_JOBS_PER_WORKER` in `.env`. That's for each replica, and a Serverless deployment has one. The others wait.

Nothing limits how many runs it starts in a day. It can subscribe to a schedule, or to an event that it writes itself, so look at it now and then, and set a [spend limit](https://docs.langchain.com/langsmith/llm-gateway-spend-policies) in the gateway.

## What hasn't been tried

Its tests use a real Switchboard and the real LangGraph worker, and stand-ins for the model, the deployment, LangSmith and GitHub. It hasn't been deployed yet. So the proxy rules haven't run in a real sandbox, and the gateway hasn't been called with a deployment's key.

## Next

- [Agent runs](agent-runs.md) has what a run can do in the log.
- [The LangGraph worker](../workers/langgraph.md) says how deliveries become runs.
