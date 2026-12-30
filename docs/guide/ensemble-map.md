---
title: The map
description: See which events start which agents, who writes what, and how that changed.
---

The server has a page that draws everything you've defined, from the log itself. Open http://127.0.0.1:7922/map on the machine that runs it. There's nothing to set up.

![A failed check leads to an agent that fixes it. The event it writes leads to a second agent, which reviews the fix.](images/ensemble-map.png)

## Read the map

White boxes are event types, dark ones are targets, grey ones are projections, and round ones are whoever else writes to the log. Types that share a prefix share a box when something reads them all, such as `ci.check.*`.

| line | means |
| --- | --- |
| solid | a subscription delivers these events to that target |
| dashed | this name has written events of that type |
| dotted | a projection reads these events, or another projection |

Solid and dotted lines come from your definitions, so they're there before anything happens. A dashed line appears with the first event. It goes by `_appended_by`, so it's as reliable as the name that the writer gave.

Click a line or a box to see its SQL, and what a shared box stands for.

## See how it changed

The page follows the log, so a new subscription appears as soon as it's created. Drag the slider, use the arrows or press Play to go back. Each step is a position where the map changed: something was created, altered or dropped, or someone wrote a type for the first time. **Live** goes back to the present.

The address has the position in it, so you can send someone a link to it.

The map doesn't show deliveries or runs. For those, see [what to do when a delivery fails](subscriptions.md#when-a-delivery-fails).

## Who can open it

The map can only read. It has no login, so whoever can reach the server can see your definitions and who writes what. Pages on other sites can't read it, not even from an [allowed origin](running-the-server.md#let-a-web-page-read-it). If you reach the server by a name other than `localhost`, pass that name as `--allow-host`.
