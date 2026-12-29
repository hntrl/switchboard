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

`WITH` holds the options that the target's type asks for. `SHOW TARGET TYPES` lists them.

## Choose the key

`PARTITION BY` is the most important choice you make here. Each different value is a key, and each key has:

- **its own session,** such as one Claude session for each support thread
- **its own order,** with one delivery at a time
- **its own failures,** so one bad event doesn't hold up the rest

Pick what the agent should remember together. For pull requests that's `repo, number`, and for support it's the thread. Without `PARTITION BY` there's a single key, so everything goes to one session, one at a time.

You can't change the key later. Create a new subscription instead.

## Wait for a burst to end

People send three messages when one would do. `COALESCE AFTER 5 SECONDS` waits until a key has been quiet for that long, then delivers everything that's waiting as one batch. Without it, each event is a delivery of its own.

## Avoid loops

An agent that writes the kind of event it's subscribed to wakes itself up. The `WHERE` above prevents that by leaving out the agent's own messages. Giving the agent's results an event type of their own works too, and it's usually clearer.

`<>` is never true for NULL, so a message with no `author` is left out as well.

## When a delivery fails

A failed delivery is tried again with the same events. After 5 failures, or your `MAX ATTEMPTS`, the key parks. Its later events wait behind it, and the other keys go on.

```sql title="Which keys are stuck?"
SELECT subscription, key, attempts, lag
FROM system.keys
WHERE status = 'parked';
```

The reason is in the log:

```sql title="Why?"
SELECT subscription, key, positions, error
FROM system.key.parked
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
  SELECT * FROM system.key.parked WHERE subscription <> 'supervise'
  PARTITION BY subscription, key
  DELIVER TO support_agent
  WITH (prompt = 'Find out why this key parked, and record what you find.');
```

## Do it at most once

Delivery is at least once. If a worker dies halfway through, the next one gets the same events, and the agent may already have done something. For anything that mustn't happen twice, such as sending an email, record the intent first under a `UNIQUE` constraint:

```sql title="One reply for each message"
CREATE EVENT agent.support.reply_requested VERSION 1 (
  message TEXT NOT NULL, body TEXT NOT NULL,
  UNIQUE (message)
);
```

The agent inserts a request, and a small script that subscribes to requests sends the reply. If the agent runs again, its second request is refused. The script can still see a request twice, so give the service it calls the request's `_id` if it supports that.

## Change or remove it

`ALTER SUBSCRIPTION` states the whole definition again. A clause you leave out goes back to its default, but each key keeps its place:

```sql title="Give up sooner"
ALTER SUBSCRIPTION answer_threads AS
  SELECT * FROM support.message.posted WHERE author <> 'support_agent'
  PARTITION BY channel, thread
  COALESCE AFTER 5 SECONDS
  MAX ATTEMPTS 2
  DELIVER TO support_agent
  WITH (prompt = 'Answer the thread, or say who should.');

DROP SUBSCRIPTION supervise;
```

## Next

- [Agent runs](agent-runs.md) covers what an agent can do from inside a delivery.
- [Workers](../workers/overview.md) has the options of each target type.
- [The reference](../reference/sql/subscriptions.md) has every clause.
