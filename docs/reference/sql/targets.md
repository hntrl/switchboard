---
title: Targets
description: CREATE and DROP TARGET TYPE, and CREATE, ALTER and DROP TARGET.
---

A target is a named place that subscriptions deliver to. Its type says which options it takes. A [worker](../../workers/overview.md) creates its own target type when it starts, so most of the time you only create targets.

## CREATE TARGET TYPE

```sql title="What a worker runs"
CREATE TARGET TYPE IF NOT EXISTS mailer VERSION 1
  TARGET OPTIONS (sender TEXT NOT NULL, retries INT DEFAULT 3)
  SUBSCRIPTION OPTIONS (subject TEXT NOT NULL);
```

| part | |
| --- | --- |
| `VERSION n` | the version of these options. Required |
| `TARGET OPTIONS (…)` | what a target of this type takes, in `OPTIONS` |
| `SUBSCRIPTION OPTIONS (…)` | what a subscription to one takes, in `WITH` |
| `NOT NULL` | the option has to be set |
| `DEFAULT value` | what it is when it isn't set. NULL without one |

Options have the same [types](overview.md#types) as columns.

To change a type, create it again with a higher version. The new options have to accept what existing targets and subscriptions set. With `IF NOT EXISTS`, a version that's the same or older than the current one changes nothing, so old and new workers can start in any order.

`DROP TARGET TYPE mailer` removes a type that no target uses.

## CREATE TARGET

```sql title="Create a target"
CREATE TARGET notices TYPE mailer OPTIONS (sender = 'bot@example.com');
```

A wrong or missing option is an error here, not at the first delivery. A target can be created before any worker serves it. Events wait until one does.

Don't put secrets in options. They're in the log, like every statement.

## ALTER TARGET

```sql title="Change one option"
ALTER TARGET notices OPTIONS (retries = 5);

ALTER TARGET notices OPTIONS (retries = NULL);
```

Changes the options you name and keeps the rest. `NULL` puts one back to its default. Every subscription that delivers to the target gets the change.

## DROP TARGET

```sql title="Remove a target"
DROP TARGET notices;
```

A target that a subscription delivers to can't be dropped.

## SHOW TARGETS

`SHOW TARGETS` lists targets with their options, how many workers are online and how many events wait. `SHOW TARGET TYPES` lists types with their definitions. See [System objects](../system-objects.md#systemtargets) for the columns.
