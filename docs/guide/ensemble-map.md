---
title: The map
description: See what starts what, step back through the log, and find out why a key is stuck.
---

The server has a page that draws everything you've defined, from the log itself. Open http://127.0.0.1:7922/map on the machine that runs it. There's nothing to set up.

![An event type leads to an agent, whose own event leads to the next agent. A panel lists the keys of one subscription, and what happened for one of them.](images/ensemble-map.png)

## Read the map

White boxes are event types, dark ones are targets, grey ones are projections, and round ones are whoever else writes to the log. Types that have the same prefix and the same arrows share a box, such as `ci.check.*`.

| line | means |
| --- | --- |
| solid | a subscription delivers these events to that target |
| dashed | this name has written events of that type |
| dotted | a projection reads these events, or another projection |

Solid and dotted lines come from your definitions, so they're there before anything happens. A dashed line appears with the first event. It goes by `_appended_by`, the name that the writer gave.

A red line has a [parked key](subscriptions.md#when-a-delivery-fails). A target says how many keys wait for it, and whether it has no worker.

## Step back through the log

Drag the slider, use the arrows, or press Play. The map becomes what was defined at that position, and lights up in orange the event there, who wrote it, and the subscriptions that delivered it. **Live** goes back to the end of the log and follows it.

What the log doesn't record can't be replayed. Backlogs and parked keys are only known as they are now, so the map leaves them out of the past, and lists are marked "as they are now".

## Find out what happened for a key

Click a solid line for its subscription and its keys, then a key for its story: the events, when each delivery started and how it ended, and the error if it failed.

- **Each writer has a column**, and a bar shows how long a delivery took.
- **A line between two events is recorded, never guessed.** The later one has the earlier one in `_in_response_to`, which is filled in when an agent writes with its delivery's credentials. Without that, there's no line, even if one event did lead to the other.
- **Deliveries go back 7 days.** [`system.deliveries`](../reference/system-objects.md#systemdeliveries) keeps them that long after they end. Events stay.

The address keeps what you're looking at, so you can send someone a link to a key or a position.

## Who can open it

The map can only read. It has no login, so whoever can reach the server can see everything in the log. Pages on other sites can't read through it, not even from an [allowed origin](running-the-server.md#let-a-web-page-read-it). If you reach the server by a name other than `localhost`, pass that name as `--allow-host`.

To resume a parked key that you found there, use [`RESUME KEY`](../reference/sql/subscriptions.md#resume-key).
