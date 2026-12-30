---
title: Shared definitions
description: Write down once how a number is calculated, so that every agent gives the same answer. Shown on ARR from Stripe and Salesforce.
---

Ask three agents for your annual recurring revenue (ARR) and you can get three numbers. One only looks in Stripe, one only in Salesforce, and one counts a customer in both. The way out is to write the calculation down once, as a projection, and have every agent read that.

## Attach the systems that know

Self-serve customers pay through Stripe, and bigger ones sign a contract in Salesforce. Attach both, so that what changes there is added to the log:

```sql title="Attach Stripe"
ATTACH MCP SERVER stripe URL 'https://stripe.example.com/mcp'
  LISTEN subscription.changed;
```

```sql title="Attach Salesforce"
ATTACH MCP SERVER sfdc URL 'https://salesforce.example.com/mcp'
  LISTEN contract.changed;
```

> These URLs, and the events on this page, are examples. A server has to offer MCP Events, and as of December 2026 the documentation of Stripe's and Salesforce's own MCP servers only lists tools. Until yours does, have a script `CREATE` these two event types and `INSERT` the events. The rest of this page stays the same.

The names and columns come from the servers. Here, both send a `customer`, which has to be the same text in both, such as the customer's domain. Stripe adds `monthly`, the dollars it bills each month, and Salesforce adds `yearly`, the dollars a contract is worth each year. Both are 0 when there's nothing to pay, as in a trial or after it ends.

Listening starts from now, so insert the customers you already have, once:

```sql title="Customers you already have"
INSERT INTO stripe.subscription.changed (customer, monthly)
VALUES ('acorn.example', 200), ('dune.example', 100);

INSERT INTO sfdc.contract.changed (customer, yearly)
VALUES ('birch.example', 36000);
```

Without this the total leaves them out until something about them changes.

## Say how it's calculated

Here's the rule, the way a person would say it: ARR is Stripe subscriptions times twelve, plus Salesforce contracts. Once a customer signs a contract, only count that.

The agent you tell that to writes it as a projection, with a row for each customer:

```sql title="How ARR is calculated"
CREATE PROJECTION arr AS
  SELECT customer, coalesce(
    latest_by_position((data ->> 'yearly')::INT),
    latest_by_position((data ->> 'monthly')::INT) * 12
  ) AS yearly
  FROM stripe.subscription.changed, sfdc.contract.changed
  GROUP BY customer;
```

`latest_by_position` takes the last value that isn't NULL, so it finds each customer's latest contract and latest price. `coalesce` takes the contract if there is one, and the subscription if not. Only one of the two events has each amount, so it's read from `data`.

A contract that ended is 0, and so is the customer, whatever Stripe says. If yours can go back to a subscription, say so in the rule.

## Get the same answer

Later, Dune moves from its subscription to a contract. The event comes from Salesforce by itself. To follow along without it, insert the event:

```sql title="Dune signs a contract"
INSERT INTO sfdc.contract.changed (customer, yearly)
VALUES ('dune.example', 12000);
```

Now ask any agent what ARR is. The total is a `SELECT`, because a projection can't be grouped again by another one:

```sql title="What's our ARR?"
SELECT sum(yearly) AS arr FROM arr;
```

```json title="ARR"
{ "rows": [{ "arr": 50400 }], "truncated": false }
```

That's 2,400 from Acorn, 36,000 from Birch and 12,000 from Dune, whose subscription isn't counted on top. The agent didn't have to know that rule, because the projection does. One that hasn't heard of the projection can find it with `SHOW PROJECTIONS`. It helps to name it in the agent's instructions.

```sql title="Who is it from?"
SELECT customer, yearly FROM arr ORDER BY yearly DESC;
```

```json title="ARR by customer"
{
  "rows": [
    { "customer": "birch.example", "yearly": 36000 },
    { "customer": "dune.example", "yearly": 12000 },
    { "customer": "acorn.example", "yearly": 2400 }
  ],
  "truncated": false
}
```

## Look back

On a fresh log, Dune's contract is at position 9. Read the projection as it was just before:

```sql title="What was it before Dune signed?"
SELECT sum(yearly) AS arr FROM arr AS OF POSITION 8;
```

```json title="ARR before Dune signed"
{ "rows": [{ "arr": 39600 }], "truncated": false }
```

Each row also has `_sources`, the positions of the events behind it, so you can check any number against what Stripe or Salesforce sent.

## Change the rule

If you decide that subscriptions and contracts should add up after all, change the projection with `ALTER PROJECTION`. It's worked out again from the whole log. Reads are refused until that's done, so no agent gets the old number, and then every one gets the new one. [Projections](projections.md) has the rest.
