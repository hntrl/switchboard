---
title: Daily reports
description: Collect what merges during a day, and give it to an agent all at once to write up.
---

A report about a day needs everything from that day at once, not one event at a time. This page collects each day's merged pull requests and hands them to an agent, which writes the report.

## Record what merges

```sql title="What a merge looks like"
CREATE EVENT repo.pr.merged VERSION 1 (
  day TEXT NOT NULL,
  number INT NOT NULL,
  title TEXT NOT NULL
);
```

`day` is the date of the merge, such as `2026-12-28`. Whatever inserts the event fills it in, such as a webhook handler or a step in CI, because a subscription can't work out a date from a time. This page uses UTC days. To count days somewhere else, write the date it was there.

## Ask for the report

Tell your agent what you want: a report each day of what merged. The report agent needs a place to work, and an event to put its report in:

```sql title="Who writes the report"
CREATE TARGET reporter TYPE claude OPTIONS (repo_path = '/workspace/app');

CREATE EVENT agent.reporter.report_written VERSION 1 (
  day TEXT NOT NULL, body TEXT NOT NULL,
  UNIQUE (day)
);
```

And a subscription that collects the merges:

```sql title="A report for each day"
CREATE SUBSCRIPTION daily_report AS
  SELECT * FROM repo.pr.merged
  PARTITION BY day
  COALESCE AFTER 1 DAY
  DELIVER TO reporter
  WITH (prompt = 'Write up what merged that day, and record it as report_written.');
```

`COALESCE AFTER 1 DAY` waits until a key has had no new events for a day, then delivers all that it has. `PARTITION BY day` makes each day a key of its own, so Tuesday's merges don't hold up Monday's report.

> Without `PARTITION BY day` there's one key for everything, and each merge starts the wait again. A repo with a merge every day would never get a report.

## When it arrives

A day's report starts one day after the last merge of that day. If Monday's last merge is at 17:40, the report agent gets all of Monday's at 17:40 on Tuesday. The time changes with the last merge. For a report at a set time, [subscribe to a schedule](subscriptions.md#deliver-at-a-set-time) and have the agent read what merged.

- A day without merges has no report.
- If no worker is running then, the merges wait until one is.
- A merge that's inserted after its day was delivered goes out by itself, a day later. The report is already written by then, so the agent's second one for that day isn't added.
- A delivery holds up to 1000 events. The rest of a longer day come in another one.

## Try it

```sql title="Things merge"
INSERT INTO repo.pr.merged (day, number, title)
VALUES ('2026-12-28', 214, 'Faster exports'),
       ('2026-12-28', 217, 'Dark mode'),
       ('2026-12-28', 218, 'Fix Safari sign-in'),
       ('2026-12-29', 221, 'Search by label');
```

Each day waits on its own:

```sql title="What's waiting?"
SELECT key, lag FROM system.keys WHERE subscription = 'daily_report';
```

```json title="Two days waiting"
{
  "rows": [
    { "key": "2026-12-28", "lag": 3 },
    { "key": "2026-12-29", "lag": 1 }
  ],
  "truncated": false
}
```

To see a delivery without waiting a day, create the subscription with `COALESCE AFTER 5 SECONDS` instead.

The agent gets Monday's three merges in one delivery, and records what it wrote:

```sql title="The report agent writes it"
INSERT INTO agent.reporter.report_written (day, body)
VALUES ('2026-12-28', 'Three pull requests merged. Exports are faster and the app has a dark mode. Signing in works in Safari again.');
```

Anyone can read it, and another subscription can post it where your team will see it:

```sql title="What merged on Monday?"
SELECT body FROM agent.reporter.report_written WHERE day = '2026-12-28';
```

## Next

- [Subscriptions](subscriptions.md) has more on keys, and on waiting for a burst to end.
- [The Claude worker](../workers/claude.md) has the options of the target, and how to start it.
