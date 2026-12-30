---
title: Subscriptions
description: Send events to an agent, in order for each key, with retries.
---

A subscription is a query with somewhere to deliver. New events that match it wait in a queue until a worker takes them, so nothing is lost while the worker is down.

## Create one

You need an event type and a target. The target's type comes from the [worker](../workers/overview.md) that serves it, here Claude:

```sql title="Answer support threads"
CREATE EVENT support.message.posted VERSION 1 (
  channel TEXT NOT NULL, thread TEXT NOT NULL, author TEXT, body TEXT NOT NULL
);

CREATE TARGET support_agent TYPE claude OPTIONS (repo_path = '/workspace/support');

CREATE SUBSCRIPTION answer_threads AS
  SELECT * FROM support.message.posted WHERE author <> 'support_agent'
  PARTITION BY channel, thread
  COALESCE AFTER 5 SECONDS
  DELIVER TO support_agent
  WITH (prompt = 'Answer the thread, or say who should.');
```

It covers what happens from now on. Add `FROM POSITION 0` to start from the beginning of the log.

`WITH` holds the options that the target's type asks for. `SHOW TARGET TYPES` lists them. An option is a constant, as here, or the name of a column of the event, which gives each delivery its own value.

## Deliver at a set time

To start an agent at a time instead of when something happens, read from `CRON`:

```sql title="Every weekday at 9:00"
CREATE SUBSCRIPTION morning_summary AS
  SELECT * FROM CRON('0 9 * * 1-5', 'America/Los_Angeles')
  DELIVER TO support_agent
  WITH (prompt = 'Summarize the threads that are still open.');
```

The schedule is minute, hour, day of month, month and day of week, as in cron. Without a time zone it's UTC. The delivery holds only the time it was for, so say in the prompt what the agent should look up.

If the server was down at 9:00, the agent gets the last time it missed once it's back. [The reference](../reference/sql/subscriptions.md#cron) has the whole syntax, and what happens when clocks change.

## Choose the key

`PARTITION BY` is the most important choice you make here. Each different value is a key, and each key has:

- **its own order,** with one delivery at a time
- **its own failures,** so one bad event doesn't hold up the rest
- **its own session,** such as one Claude session for each support thread, unless you [choose another](#choose-the-thread)

Pick what the agent should remember together. For pull requests that's `repo, number`, and for support it's the thread. Without `PARTITION BY` there's a single key, so everything goes one at a time.

You can't change the key later. Create a new subscription instead.

## Choose the thread

`PARTITION BY` groups events for delivery. `thread_id` says where they go. Without it, each key has a session of its own, which the worker creates the first time. To use one that already exists, or to share one between subscriptions, name it:

```sql title="Go on with the thread your app opened"
CREATE EVENT support.ticket.updated VERSION 1 (ticket TEXT NOT NULL, thread TEXT, status TEXT NOT NULL);

CREATE SUBSCRIPTION follow_tickets AS
  SELECT * FROM support.ticket.updated
  PARTITION BY ticket
  DELIVER TO support_agent
  WITH (prompt = 'Tell the customer what changed.', thread_id = thread);
```

It's a column of the event, or text such as `'daily-triage'` for one thread that gets everything. A UUID is the id of the session itself. Any other text gets a UUID of its own, the same in every subscription, so two that say `'daily-triage'` share a session. When the column is NULL, the event goes to its key's own session.

LangGraph queues the runs of a thread, and a Codex, Claude or Pi worker runs them in turn, whichever keys and subscriptions they come from. Two worker processes don't know of each other's turns and can open the same session at once, so run one for each of those targets.

## Wait for a burst to end

People send three messages when one would do. `COALESCE AFTER 5 SECONDS` waits until a key has been quiet for that long, then delivers everything that's waiting as one batch. Without it, each event is a delivery of its own.

## Avoid loops

An agent that writes the kind of event it's subscribed to wakes itself up. The `WHERE` above prevents that by leaving out the agent's own messages. Giving the agent's results an event type of their own works too, and it's usually clearer.

`<>` is never true for NULL, so a message with no `author` is left out as well.

## When a delivery fails

A delivery fails when its run can't be started: the target is misconfigured, the harness refuses, or the worker dies first. It's tried again with the same events, after 1 second, then 2, then 4, up to a minute apart. To wait differently, say so in the subscription, as in `RETRY AFTER 10 SECONDS UP TO 5 MINUTES`. A run that fails later [isn't tried again](agent-runs.md#when-a-run-fails). After 5 failures, or your `MAX ATTEMPTS`, the key parks. Its later events wait behind it, and the other keys go on.

```sql title="Which keys are stuck?"
SELECT subscription, key, attempts, lag
FROM system.keys
WHERE status = 'parked';
```

Each failed attempt is in the log, with the reason. The one that parked the key says so:

```sql title="Why?"
SELECT name, key, positions, code, error
FROM system.error
WHERE parked = TRUE
ORDER BY _position DESC
LIMIT 10;
```

Fix the cause and try again, or give up on the event:

```sql title="Get it moving"
RESUME KEY answer_threads '["help", "1717"]';
```

`SKIP EVENT answer_threads '["help", "1717"]' AT 1849302` moves past the event at that position. A key with several columns is a JSON array, as `system.keys` shows it. With one column, it's just the value.

Since parking is an event, another agent can subscribe to it and look into what went wrong:

```sql title="An agent that looks after the others"
CREATE SUBSCRIPTION supervise AS
  SELECT * FROM system.error WHERE parked = TRUE
  PARTITION BY name, key
  DELIVER TO support_agent
  WITH (prompt = 'Find out why this key parked, and record what you find.');
```

Its own failed deliveries aren't recorded, so it never sets itself off. `system.keys` shows whether it's stuck.

### When the query fails on an event

A query can fail on an event too, such as `body::INT` on text that isn't a number. So can an event type's `UPCAST` that it needs. That's not a failed delivery: the event is skipped, and the others still go out. The same goes for an event with NULL in a column that a `NOT NULL` option needs. [`system.error`](../reference/system-objects.md#systemerror) says which, and why:

```sql title="What was skipped?"
SELECT name, position, code, error
FROM system.error
WHERE kind = 'subscription' AND outcome = 'event_skipped'
ORDER BY _position DESC
LIMIT 10;
```

## Do it at most once

Delivery is at least once. If a worker dies after starting a run and before it can say so, the next one gets the same events, and the agent may already have done something. For anything that mustn't happen twice, such as sending an email, record the intent first under a `UNIQUE` constraint:

```sql title="One reply for each message"
CREATE EVENT agent.support.reply_requested VERSION 1 (
  message TEXT NOT NULL, body TEXT NOT NULL,
  UNIQUE (message)
);
```

The agent inserts a request, and a small script that subscribes to requests sends the reply. If the agent runs again, its second request is refused. The script can still see a request twice, so give the service it calls the request's `_id` if it supports that.

## Change or remove it

`ALTER SUBSCRIPTION` states the whole definition again. A clause you leave out goes back to its default, but each key keeps its place:

```sql title="Wait longer, and give up sooner"
ALTER SUBSCRIPTION answer_threads AS
  SELECT * FROM support.message.posted WHERE author <> 'support_agent'
  PARTITION BY channel, thread
  COALESCE AFTER 5 SECONDS
  MAX ATTEMPTS 2
  RETRY AFTER 1 MINUTE
  DELIVER TO support_agent
  WITH (prompt = 'Answer the thread, or say who should.');

DROP SUBSCRIPTION supervise;
```

## Next

- [Agent runs](agent-runs.md) covers what an agent can do from inside a delivery.
- [Workers](../workers/overview.md) has the options of each target type.
- [The reference](../reference/sql/subscriptions.md) has every clause.
