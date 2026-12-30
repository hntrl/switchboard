---
title: A task handler
description: One agent that looks after your tasks in Slack, on a thread for each conversation and each task.
---

You tell it what's on your plate in Slack. It keeps track, does what it can, watches pull requests, and comes back when something needs you. [examples/handler](../../examples/handler/README.md) has all of it, in Python.

You talk to it in a Slack channel, and that part is a [Managed Deep Agents channel](https://docs.langchain.com/langsmith/python/managed-agents-channels-slack). Its tasks are in Switchboard: they're events, and everything that starts a run on one is a subscription.

## Many threads, one agent

An agent with one long conversation forgets, and does one thing at a time. This one has a thread for each Slack conversation, `slack:<channel>:<ts>`, and one for each task, `task:<id>`. They work side by side, and each remembers only its own.

A conversation hands a task its work by inserting an event. Here's a smaller version of what the example has:

```sql title="What starts a run on a task"
CREATE EVENT thread.message VERSION 1 (
  to_thread TEXT NOT NULL, reply_to TEXT, body TEXT NOT NULL
);

CREATE TARGET TYPE IF NOT EXISTS mda VERSION 1
  TARGET OPTIONS (channel_url TEXT NOT NULL);

CREATE TARGET handler TYPE mda
  OPTIONS (channel_url = 'https://handler.example.com/channels/switchboard/events');

CREATE SUBSCRIPTION thread_messages AS
  SELECT to_thread AS thread, _id AS event, reply_to, body AS prompt
  FROM thread.message
  PARTITION BY to_thread
  DELIVER TO handler;
```

```sql title="Ask a task"
INSERT INTO thread.message (to_thread, reply_to, body)
VALUES ('task:login', 'slack:C0123:1767225600.000100', 'Fix the login bug in acme/app');
```

`worker.py` takes the delivery and posts it to a second channel of the agent, `channels/switchboard.py`, which starts a run on the task's thread. A thread works on one message at a time, and the worker keeps trying until it's free. If the same delivery arrives twice, the channel starts nothing for the second.

When the run ends, the agent's middleware logs its final message as `thread.run_ended`, or the error if it failed. With a `reply_to`, the answer goes back too: the channel posts it in the Slack thread that asked, and a subscription hands it to a task that did. Without one, you hear nothing unless the agent decides to tell you.

## Waiting takes no run

A task that waits for a review ends its run. Before that it sets a watch, which is a subscription on that pull request, or on another task's status. A reminder is an event with a subscription that has `COALESCE AFTER 3 DAYS`. When one fires, the thread goes on where it was, and closing the task drops them.

The agent does this with two commands in its sandbox, `task` and `watch`. It never writes SQL. Each event they insert is `IN RESPONSE TO` the one that started the run, so you can follow the work from one task to the next.

## Talking in Slack

It sees every message of yours in the channel. Only its Slack tools reach you there: `reply_in_slack`, `react_in_slack`, and `no_reply_needed`, for a message that isn't meant for it. It can't use the last one when you mention it. A run that would end without any of them is asked again, twice, and then its text is posted anyway. In a DM, its final message is the answer.

A task can start a thread in the channel, or write in one, with `slack_post_message`.

## Run it

You need a machine that stays on for Switchboard and what's around it, a [LangSmith](https://smith.langchain.com) account for the agent, and a Slack workspace. All of it is from a checkout, as in [Getting started](getting-started.md).

> **Whoever has the agent's token can run any statement.** The proxy keeps everyone else out, but there are no permissions behind it: a run that's talked into it could read the whole log, write to it, or add a target. The worker sends the channel's secret to every target it serves, so have it serve only `handler`, and give this agent a Switchboard of its own.

1. **Settings.** In `examples/handler`, copy `.env.example` to `.env` and `.env.local.example` to `.env.local`, and fill them in. The first goes to the deployment, and the second stays here. You know `DEPLOYMENT_URL` only after step 4.
2. **Start Switchboard, the bridge and the proxy**, each in its own terminal:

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
3. **Give the agent its tokens.** They're connections, and its sandbox never sees them. Put the first in a file:

   ```sh
   uvx --from managed-deepagents==0.11.7 mda connections create handler-github --secret-from-file github.txt
   uvx --from managed-deepagents==0.11.7 mda connections create handler-switchboard --secret-from-env SWITCHBOARD_TOKEN
   ```

   They are a GitHub token that can push to your repos, and the `SWITCHBOARD_TOKEN` in `.env`. Delete the file afterwards. The agent opens draft pull requests as you, so choose the repos with care.
4. **Deploy it**, and put its URL in `.env.local`:

   ```sh
   uvx --from managed-deepagents==0.11.7 mda deploy
   ```

   The first time, it asks which Slack app to use, and can make one. Invite the app to the channel in `HANDLER_CHANNEL_ID`.
5. **Attach the bridge and create the rest:**

   ```sh
   uv run --all-packages --env-file .env --env-file .env.local \
     apply.py sql/attach.sql sql/tasks.sql sql/routes.sql
   ```

6. **Start the worker:**

   ```sh
   uv run --all-packages --env-file .env worker.py --target handler
   ```

Now say something in the channel.

## What it can miss

- The bridge asks GitHub once a minute, and only about pull requests that involve you. What it finds waits there for 30 days if Switchboard is down.
- What you say in Slack doesn't go through Switchboard, so it isn't in the log, and a message can be lost while the deployment is down.
- If the deployment restarts during a run, nobody may hear how the run ended. An answer that Slack refuses is only in the deployment's logs, and in `thread.run_ended`.
- A task that's busy takes its next message once it's free. A run that never ends holds up its task.
- If a thread stops answering, see whether [its key is parked](subscriptions.md#when-a-delivery-fails).

## Next

- [MCP servers](mcp-servers.md) has the rest about attaching a source of events.
- [Write a worker](../workers/custom.md) says how one like `worker.py` works.
