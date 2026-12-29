---
title: Shared definitions
description: Write down once how a number is calculated, so that every agent gives the same answer. Shown on ARR.
---

Ask three agents for your annual recurring revenue (ARR) and you can get three numbers. One counts trials, one forgets who left, and one multiplies last month's invoices. The way out is to write the calculation down once, as a projection, and have every agent read that.

## Say how it's calculated

Here's the rule, the way a person would say it: ARR is the monthly price of every active subscription, times twelve. Leave out trials.

It needs one event type. Your billing system inserts an event whenever a subscription starts, changes or ends:

```sql title="What billing reports"
CREATE EVENT billing.subscription.changed VERSION 1 (
  customer TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('trial', 'active', 'ended')),
  monthly INT NOT NULL
);
```

And the rule itself, with a row for each customer:

```sql title="How ARR is calculated"
CREATE PROJECTION arr AS
  SELECT customer, latest_by_position(
    CASE WHEN status = 'active' THEN monthly * 12 ELSE 0 END
  ) AS yearly
  FROM billing.subscription.changed
  GROUP BY customer;
```

Only a customer's latest event counts. If it's active, that's twelve times the price. A trial and a subscription that ended are both 0.

## Let it change

Acorn and Birch sign up, Cedar starts a trial, and Acorn moves to a bigger plan:

```sql title="Customers sign up"
INSERT INTO billing.subscription.changed (customer, status, monthly)
VALUES
  ('Acorn', 'active', 100),
  ('Birch', 'active', 300),
  ('Cedar', 'trial', 500),
  ('Acorn', 'active', 200);
```

## Get the same answer

Any agent can read it. The total is a `SELECT`, because a projection can't be grouped again by another one:

```sql title="What's our ARR?"
SELECT sum(yearly) AS arr FROM arr;
```

```json title="ARR"
{ "rows": [{ "arr": 6000 }], "truncated": false }
```

That's (200 + 300) × 12. The agent didn't have to know about trials, because the projection does. An agent that doesn't know the projection exists can find it with `SHOW PROJECTIONS`. It helps to name it in the agent's instructions.

## Look back

Then Birch leaves, and ARR drops to 2400:

```sql title="A customer leaves"
INSERT INTO billing.subscription.changed (customer, status, monthly)
VALUES ('Birch', 'ended', 0);
```

On a fresh log that event is at position 7. Read the projection as it was at position 6 to see what it said before:

```sql title="Before Birch left"
SELECT customer, yearly, _sources
FROM arr AS OF POSITION 6
ORDER BY customer;
```

```json title="ARR before Birch left"
{
  "rows": [
    { "customer": "Acorn", "yearly": 2400, "_sources": [3, 6] },
    { "customer": "Birch", "yearly": 3600, "_sources": [4] },
    { "customer": "Cedar", "yearly": 0, "_sources": [5] }
  ],
  "truncated": false
}
```

`_sources` are the positions of the events behind each row, so you can check any number against what billing reported.

## Change the rule

If you decide that trials count after all, change the projection with `ALTER PROJECTION`. It's worked out again from the whole log, and every agent that reads it gets the new number. [Projections](projections.md) has the rest.
