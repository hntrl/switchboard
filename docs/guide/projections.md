---
title: Projections
description: Keep a query's result up to date, and read it as it is now or as it was.
---

The log says everything that happened. Often you want to know how things stand: which pull requests are open, or what was said in a conversation. A projection is a query whose result is kept up to date as events arrive, and you read it like a table.

## Create one

```sql title="The state of each pull request"
CREATE EVENT code.pr.opened VERSION 1 (repo TEXT NOT NULL, number INT NOT NULL, author TEXT);
CREATE EVENT code.pr.merged VERSION 1 (repo TEXT NOT NULL, number INT NOT NULL, author TEXT);

INSERT INTO code.pr.opened (repo, number, author)
VALUES ('acme/app', 101, 'grace'), ('acme/app', 102, 'ada');

INSERT INTO code.pr.merged (repo, number, author) VALUES ('acme/app', 101, 'grace');

CREATE PROJECTION prs AS
  SELECT repo, number,
         latest_by_position(author) AS author,
         latest_by_position(_event) AS last_event
  FROM code.pr.opened, code.pr.merged
  GROUP BY repo, number;
```

A projection covers the whole log, not only what comes after it. Its name has no dot, which is how you can tell it from an event type.

```sql title="What's still open?"
SELECT number, author FROM prs WHERE last_event = 'code.pr.opened';
```

```json title="Result"
{ "rows": [{ "number": 102, "author": "ada" }], "truncated": false }
```

`count`, `sum`, `min`, `max`, `latest_by_position`, `collect_list` and `collect_set` are built in. You can use them in a plain `SELECT` too, so try the query there first. Keep it as a projection when it's read often, or when something else builds on it.

## Read your own writes

A projection is updated just after the event is added, so it can be a moment behind. If you just inserted something, wait for its `_position`:

```sql title="Wait until position 5 is in"
SELECT number, last_event FROM prs WITH (MIN_POSITION = 5);
```

## Show it on a web page

A page can follow a query with the [TypeScript SDK](../workers/typescript-sdk.md#live). It gets the rows now, and again each time they change:

```ts title="Pull requests that are open right now"
import { Switchboard } from "@switchboard/sdk";

const layer = new Switchboard("http://127.0.0.1:7922");
const open = "SELECT count(*) AS n FROM prs WHERE last_event = 'code.pr.opened'";

for await (const [row] of layer.live(open)) {
  document.title = `${row?.n} open`;
}
```

The server answers a page only if you [allow its origin](running-the-server.md#let-a-web-page-read-it). There's no login, so any page on that origin can read everything in the log. Don't do this on the public internet.

[Live agent cards](live-agent-cards.md) is a whole page built this way.

## Go back in time

Add `AS OF POSITION` to see the result as it was then. Before position 5, pull request 101 was still open:

```sql title="Before the merge"
SELECT number, last_event FROM prs AS OF POSITION 4;
```

That answers what an agent could have known when it made a decision. It's worked out again from the log, so it's slower than reading the current rows.

Every row also has `_sources`, the positions of the events it came from:

```sql title="Where did this row come from?"
SELECT number, _sources FROM prs WHERE number = 101;
```

## Combine two things

A projection can join another one to an event type. This one adds a triage verdict to each open pull request:

```sql title="Open pull requests with their verdict"
CREATE EVENT agent.triage.pr_triaged VERSION 1 (
  repo TEXT NOT NULL, number INT NOT NULL, severity TEXT,
  UNIQUE (repo, number)
);

CREATE PROJECTION open_prs AS
  SELECT p.repo, p.number, p.author, t.severity
  FROM prs p
  LEFT JOIN agent.triage.pr_triaged t ON t.repo = p.repo AND t.number = p.number
  WHERE p.last_event = 'code.pr.opened';
```

Each query takes one step, with at most one join and no subqueries. For more, build a projection on a projection. `open_prs` reads the rows that `prs` keeps, and the two are updated together, so they always agree.

## Count the rows of another

A projection can also group another one's rows. This one keeps the number of open pull requests in each repository:

```sql title="Open pull requests in each repository"
CREATE PROJECTION open_per_repo AS
  SELECT repo, count(*) AS open
  FROM prs
  WHERE last_event = 'code.pr.opened'
  GROUP BY repo;
```

```sql title="Which has the most?"
SELECT repo, open FROM open_per_repo ORDER BY open DESC;
```

```json title="Result"
{ "rows": [{ "repo": "acme/app", "open": 1 }], "truncated": false }
```

When a pull request is merged it leaves the count, because its row in `prs` no longer passes the `WHERE`. Grouping the events themselves couldn't do that: they stay in the log.

## Split a conversation into sessions

`WINDOW SESSION` starts a new row when a group has been quiet for long enough:

```sql title="Conversations, split at 30-minute gaps"
CREATE EVENT support.message.posted VERSION 1 (thread TEXT NOT NULL, body TEXT NOT NULL);

CREATE PROJECTION conversations AS
  SELECT thread, WINDOWSTART AS started, collect_list(body) AS messages
  FROM support.message.posted
  WINDOW SESSION (30 MINUTES)
  GROUP BY thread;
```

An agent can read the latest conversation from here before it answers, which makes this a simple kind of memory.

Summaries by a model aren't projections, because the same input doesn't give the same output twice. Have an agent write its summary as an event, and join to that.

## Write your own fold

When the built-in functions can't express it, define an aggregate: a state, and an expression that takes it to the next one.

```sql title="Merges in a row, with no new pull request in between"
CREATE AGGREGATE merge_streak(e code.pr.*) (
  STATE = INT,
  INIT = 0,
  STEP = $$ CASE WHEN e._event = 'code.pr.merged' THEN state + 1 ELSE 0 END $$
);

SELECT repo, merge_streak(*) AS streak FROM code.pr.* GROUP BY repo;
```

An aggregate can't be changed or dropped, so give a new version a new name.

## Change it, or fix it

`ALTER PROJECTION` builds the new result from the start of the log. Until that's done the projection is `rebuilding`, and reading it is an error that says how far it is. The same goes for a new one, and for any that read the one you changed. Add `WITH (MIN_POSITION = n)` to wait up to 30 seconds for it instead, with the `_position` that the `ALTER` returned.

```sql title="How far along is each one?"
SELECT name, status, position, lag, error FROM system.projections;
```

A projection that's `stopped` met an event its query fails on, such as a cast of text that isn't a number, or one its type's `UPCAST` fails on. It stays there until you `ALTER` it to a query that handles that event. It never skips one, because then it couldn't be rebuilt to the same result.

The projections that read a stopped one stop with it, and their `error` says which one to fix. The ones it reads carry on.

[The reference](../reference/sql/projections.md) has every limit on what a projection can contain.
