---
title: A task handler
description: One agent that looks after your tasks in Slack, on a thread for each conversation and each task.
---

You tell it what's on your plate in Slack. It keeps track, does what it can, watches pull requests, and comes back when something needs you. [examples/handler](../../examples/handler/README.md) has all of it, in Python.

It's one agent on LangGraph, and what makes it more than a chatbot is in Switchboard: its tasks are events, and everything that starts a run is a subscription.

## Many threads, one agent

An agent with one long conversation forgets, and does one thing at a time. This one has a thread for each Slack conversation, `slack:<channel>:<ts>`, and one for each task, `task:<id>`. They work side by side, and each remembers only its own.

They talk by inserting events. Here's a smaller version of what the example has:

```sql title="What threads say to each other"
CREATE EVENT thread.message VERSION 1 (
  to_thread TEXT NOT NULL, reply_to TEXT, body TEXT NOT NULL
);

CREATE TARGET TYPE IF NOT EXISTS langgraph VERSION 1
  TARGET OPTIONS (deployment_url TEXT NOT NULL, assistant TEXT NOT NULL)
  SUBSCRIPTION OPTIONS (input_map JSONB, thread_id TEXT);

CREATE TARGET handler TYPE langgraph
  OPTIONS (deployment_url = 'http://127.0.0.1:2024', assistant = 'handler');

CREATE SUBSCRIPTION thread_messages AS
  SELECT to_thread, reply_to, body, _id AS event FROM thread.message
  PARTITION BY to_thread
  DELIVER TO handler
  WITH (thread_id = to_thread, input_map = '{
    "messages": [{"role": "user", "content": "$body"}],
    "switchboard": {"thread": "$to_thread", "event": "$event", "reply_to": "$reply_to"}
  }');
```

A conversation hands a task its work, and says where the answer goes:

```sql title="Ask a task"
INSERT INTO thread.message (to_thread, reply_to, body)
VALUES ('task:login', 'slack:C0123:1767225600.000100', 'Fix the login bug in acme/app');
```

That starts a run on the task's thread. When it ends, the agent's middleware inserts its final message for `reply_to`, or the error if the model failed, and that starts a run on the conversation. The answer has no `reply_to` of its own, so two threads can't go back and forth.

Each message is `IN RESPONSE TO` the event that started the run, so you can follow a task from what you said in Slack to the pull request.

## Waiting takes no run

A task that waits for a review ends its run. Before that it sets a watch, which is a subscription on that pull request, or on another task's status. A reminder is an event with a subscription that has `COALESCE AFTER 3 DAYS`. When one fires, the thread goes on where it was, and closing the task drops them.

A watch belongs to the thread that sets it, so a Slack conversation can have one too. Ask it to tell you when a pull request is merged, and there's no task.

The agent does this with two commands in its sandbox, `task` and `watch`. It never writes SQL.

## Talking in Slack

On a conversation's thread, only the agent's Slack tools reach you: `reply_in_slack`, `react_in_slack`, and `no_reply_needed`, for an update that isn't worth your time. It can't use the last one on a message of yours. A run that would end without any of them is asked again, twice, and then its text is posted anyway.

A task's thread has no Slack tools. What it has to say goes back to the conversation, which decides whether you hear it.

## Run it

You need a machine that stays on for Switchboard and what's around it, a [LangSmith](https://smith.langchain.com) account for the agent, and a Slack workspace. All of it is from a checkout, as in [Getting started](getting-started.md).

> **Whoever has the agent's token can run any statement.** The proxy keeps everyone else out, but there are no permissions behind it: a run that's talked into it could read the whole log, write to it, or add a target. The worker sends your API key to every target it serves, so have it serve only `handler`, and give this agent a Switchboard of its own.

1. **Slack.** Create an app from `slack-app.yaml`, install it, and invite it to a channel of its own. You need its bot token, which the agent writes with, and an app-level token with `connections:write`, which the bridge listens with.
2. **Settings.** In `examples/handler`, copy `.env.example` to `.env` and `.env.local.example` to `.env.local`, and fill them in. The first goes to the deployment, and the second stays here. You know `DEPLOYMENT_URL` only after step 5.
3. **Start Switchboard, the bridge and the proxy**, each in its own terminal:

   ```sh
   cargo run -p switchboard-server
   ```

   ```sh
   cd examples/handler
   uv run --all-packages --env-file .env.local python -m bridge
   ```

   ```sh
   cd examples/handler
   uv run --all-packages --env-file .env proxy.py
   ```

   Put `https` in front of the proxy, which is at `http://127.0.0.1:7940`. That address is `SWITCHBOARD_URL`.
4. **Give the agent its tokens.** They're connections, and its sandbox never sees them. Put the first in a file:

   ```sh
   uvx --from managed-deepagents==0.11.7 mda connections create handler-github --secret-from-file github.txt
   uvx --from managed-deepagents==0.11.7 mda connections create handler-switchboard --secret-from-env SWITCHBOARD_TOKEN
   ```

   They are a GitHub token that can push to your repos, and the `SWITCHBOARD_TOKEN` in `.env`. Delete the file afterwards. The agent opens draft pull requests as you, so choose the repos with care.
5. **Deploy it**, and put its URL in `.env.local`:

   ```sh
   uvx --from managed-deepagents==0.11.7 mda deploy
   ```

6. **Attach the bridge and create the rest:**

   ```sh
   uv run --all-packages --env-file .env --env-file .env.local \
     apply.py sql/attach.sql sql/tasks.sql sql/routes.sql
   ```

7. **Start the worker**, with your own API key. The agent refuses runs from anyone else's:

   ```sh
   uv run --all-packages --env-file .env switchboard-langgraph \
     --url http://127.0.0.1:7922 --target handler
   ```

Now say something in the channel.

## What it can miss

- The bridge asks GitHub once a minute, and only about pull requests that involve you.
- Slack and GitHub events wait in the bridge for 30 days if Switchboard is down. If the bridge is down, it catches up on GitHub, but Slack only tries a message a few times.
- A run that crashes outright, rather than failing in the model, sends nothing back. The log still has the message, without an answer `IN RESPONSE TO` it.
- If a thread stops answering, see whether [its key is parked](subscriptions.md#when-a-delivery-fails).

## Next

- [MCP servers](mcp-servers.md) has the rest about attaching a source of events.
- [The LangGraph worker](../workers/langgraph.md) says how a delivery becomes a run.
