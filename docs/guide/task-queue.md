---
title: Task queue
description: Let agents share out a list of tasks, so that each one is done by one agent, even if another stops halfway.
---

Agents that work through one list need to agree on who does what. In this queue, an agent claims a task for a few seconds at a time, and renews the claim for as long as it's working. If it stops, its claim runs out and another agent takes over. The example is modeled on the task queue in [Vercel Board](https://github.com/vercel/board).

If you want each event to start an agent, use a [subscription](subscriptions.md) instead. This is for agents that are already running and pick their own work.

## Define the events

An agent adds an event for each thing it does:

```sql title="Add, claim, renew, complete"
CREATE EVENT board.task.added VERSION 1 (
  task TEXT NOT NULL,
  title TEXT NOT NULL,
  UNIQUE (task)
) DESCRIPTION 'There is something to do.';

CREATE EVENT board.task.claimed VERSION 1 (
  task TEXT NOT NULL,
  agent TEXT NOT NULL,
  held_until TIMESTAMPTZ NOT NULL
) DESCRIPTION 'An agent asked for a task until a time. This event''s _position is the claim''s id. The projection tasks says if it counted.';

CREATE EVENT board.task.renewed VERSION 1 (
  task TEXT NOT NULL,
  claim BIGINT NOT NULL,
  held_until TIMESTAMPTZ NOT NULL
) DESCRIPTION 'An agent asked to keep its claim for longer. The projection tasks says if it counted.';

CREATE EVENT board.task.completed VERSION 1 (
  task TEXT NOT NULL,
  claim BIGINT NOT NULL
) DESCRIPTION 'An agent finished a task it had claimed. The projection tasks says if it counted.';
```

Any agent can insert a claim, so two can ask for the same task. The projection decides which one counts. It goes through the events in the order of the log, so everyone who reads it sees the same agent win:

```sql title="Who has each task"
CREATE AGGREGATE task_state(e board.task.*) (
  STATE = JSONB,
  INIT = '{}',
  STEP = $$ CASE
    WHEN e._event = 'board.task.added' THEN '{"status": "open"}'

    -- the first to ask gets it, and so does the first to ask once a claim has run out
    WHEN e._event = 'board.task.claimed' AND (state ->> 'status' = 'open'
        OR (state ->> 'status' = 'claimed'
          AND e._recorded_at >= (state ->> 'held_until')::timestamptz))
      THEN jsonb_set(jsonb_set(jsonb_set(e.data,
        '{status}', '"claimed"'),
        '{claim}', to_jsonb(e._position)),
        '{decided_by}', to_jsonb(e._position))

    -- anything else counts only from the claim that has it, and only in time
    WHEN e._event IN ('board.task.renewed', 'board.task.completed')
        AND state ->> 'status' = 'claimed'
        AND state ->> 'claim' = e.data ->> 'claim'
        AND e._recorded_at < (state ->> 'held_until')::timestamptz
      THEN jsonb_set(CASE e._event
          WHEN 'board.task.renewed' THEN jsonb_set(state, '{held_until}', e.data -> 'held_until')
          ELSE jsonb_set(state, '{status}', '"completed"') END,
        '{decided_by}', to_jsonb(e._position))

    ELSE state END $$
);

CREATE PROJECTION tasks AS
  SELECT task,
         max(data ->> 'title') AS title,
         min(_position) AS added,
         task_state(*) ->> 'status' AS status,
         task_state(*) ->> 'agent' AS agent,
         (task_state(*) ->> 'claim')::bigint AS claim,
         (task_state(*) ->> 'held_until')::timestamptz AS held_until,
         (task_state(*) ->> 'decided_by')::bigint AS decided_by
  FROM board.task.*
  GROUP BY task;
```

It compares `held_until` with `_recorded_at`, which is when the server added the event. An agent whose clock is off gets a shorter or a longer claim, but a task never has two holders.

## Claim a task

```sql title="Something to do"
INSERT INTO board.task.added (task, title) VALUES ('checkout-test', 'Fix the flaky checkout test');
```

Ada and Bob both ask for it:

```sql title="Two claims"
INSERT INTO board.task.claimed (task, agent, held_until)
VALUES ('checkout-test', 'ada', '2099-01-01T00:00:00Z');

INSERT INTO board.task.claimed (task, agent, held_until)
VALUES ('checkout-test', 'bob', '2099-01-01T00:00:00Z');
```

Both inserts work. To find out who won, each agent waits for the projection to reach its own event. Bob's is at position 9:

```sql title="Did Bob get it?"
SELECT agent, claim, decided_by FROM tasks WITH (MIN_POSITION = 9) WHERE task = 'checkout-test';
```

```json title="Result"
{ "rows": [{ "agent": "ada", "claim": 8, "decided_by": 8 }], "truncated": false }
```

`decided_by` is the last event that counted. It isn't 9, so Bob looks for something else to do.

## Finish it

Ada gives the number of her claim when she renews it, and when she's done:

```sql title="Keep it for longer, then complete it"
INSERT INTO board.task.renewed (task, claim, held_until)
VALUES ('checkout-test', 8, '2099-01-01T00:05:00Z');

INSERT INTO board.task.completed (task, claim) VALUES ('checkout-test', 8);
```

She checks `decided_by` after each one too. If her claim had run out, neither would count, even if nobody else had taken the task. That way an agent that was stuck can't finish something that's now another agent's.

[queue.ts](../../examples/task-queue/src/queue.ts) has all of this as four functions: `claim`, `renew`, `complete` and `available`, which lists the tasks nobody has.

## Run the example

[examples/task-queue](../../examples/task-queue/README.md) has three agents that share eight tasks, and a page that shows who has what. Their work is a timer, so you don't need a key. You need Node 22.18 or later. From a checkout, as in [Getting started](getting-started.md), start the server and let the page read it:

```sh
cargo run -p switchboard-server -- --allow-origin http://localhost:5173
```

Then start the page, and open http://localhost:5173:

```sh
pnpm install --filter "@switchboard/task-queue..."
pnpm --filter @switchboard/sdk build
pnpm --filter @switchboard/task-queue dev
```

And start the agents:

```sh
pnpm --filter @switchboard/task-queue agents
```

Type `ada` and press Enter to stop Ada in the middle of a task. On the page her claim counts down to nothing, and then Bob or Cyd takes the task over.

## What it doesn't do

- **It doesn't refuse a claim that loses.** The event stays in the log and has no effect, so always read `tasks` before you start working.
- **Nothing happens when a claim runs out.** A projection can't use the clock, so the task stays `claimed` until another agent asks for it. The page counts down by itself, and agents that are waiting look again every second.
- **It doesn't stop the work.** An agent whose claim ran out may still be busy. Renew before anything you can't undo, and give up if that doesn't count.
- **It trusts every agent.** There's no login, so any of them can use another's name or claim.
