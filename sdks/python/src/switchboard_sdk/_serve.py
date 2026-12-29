import asyncio
import logging
from collections.abc import Awaitable, Callable, Collection
from dataclasses import dataclass
from functools import partial
from typing import Any

import httpx

from ._client import Lease, LeaseEnded, Refused, Switchboard

logger = logging.getLogger("switchboard_sdk")

RECHECK = 1.0
"""Seconds between looks at the catalog, and before a failed call is tried again."""

WAIT = 5.0
"""How long a `take` waits. It's never cut short, because the layer may have leased a key to it
already, so this is also how long closing a tunnel can take."""


@dataclass(frozen=True)
class Target:
    name: str
    type: str
    options: dict[str, Any]


@dataclass(frozen=True)
class Subscription:
    name: str
    origin: str
    """The subscription its keys belong to: itself, unless it was made with `DELIVER TO CURRENT`.
    A key has one session per origin."""
    options: dict[str, Any]
    target: Target


Deliver = Callable[[Subscription, Lease], Awaitable[None]]


async def serve(
    layer: Switchboard,
    deliver: Deliver,
    *,
    type: str,
    targets: Collection[str] | None = None,
    concurrency: int = 10,
    lease: float = 60,
) -> None:
    """Delivers every subscription to targets of `type`, or only to the `targets` named.

    It follows the catalog, so subscriptions can come, change and go while it runs. Each gets a
    tunnel, which delivers up to `concurrency` keys at once.

    When `deliver` returns, the key moves on. When it raises, that was a failed attempt. The lease
    is extended for as long as it runs. If the lease is lost anyway, `deliver` is cancelled, since
    another worker may have the key. Runs until cancelled, and then gives back what it holds.
    """
    tunnels: dict[str, _Tunnel] = {}
    running: set[asyncio.Task[None]] = set()
    seen = -1
    try:
        while True:
            try:
                # The change is read first, so one that lands in between is seen next time.
                changed = await _last_change(layer, since=seen)
                if changed is not None:
                    served = await _subscriptions(layer, type, targets)
                    seen = changed
                    for name in tunnels.keys() - served.keys():
                        tunnels.pop(name).closing = True
                    for name, subscription in served.items():
                        if name in tunnels:
                            tunnels[name].subscription = subscription
                            continue
                        tunnels[name] = _Tunnel(layer, deliver, subscription, concurrency, lease)
                        running.add(asyncio.create_task(tunnels[name].run()))
            except httpx.HTTPError as error:
                logger.warning("couldn't read the catalog: %r", error)
            await asyncio.sleep(RECHECK)
            for tunnel in [tunnel for tunnel in running if tunnel.done()]:
                running.remove(tunnel)
                tunnel.result()
    finally:
        for open_tunnel in tunnels.values():
            open_tunnel.stop()
        await asyncio.gather(*running, return_exceptions=True)


async def _last_change(layer: Switchboard, since: int) -> int | None:
    rows = await layer.select(
        "SELECT _position FROM system.subscription.*, system.target.* "
        f"WHERE _position > {since} ORDER BY _position DESC LIMIT 1"
    )
    return rows[0]["_position"] if rows else None


async def _subscriptions(
    layer: Switchboard, type: str, targets: Collection[str] | None
) -> dict[str, Subscription]:
    # Before the targets, so none is paired with options its target had before it was made.
    rows = await _all(layer, "SELECT name, options, deliver_to, origin FROM system.subscriptions")
    served = {
        row["name"]: Target(**row)
        for row in await _all(layer, "SELECT name, type, options FROM system.targets")
        if row["type"] == type and (targets is None or row["name"] in targets)
    }
    return {
        row["name"]: Subscription(
            name=row["name"],
            origin=row["origin"] or row["name"],
            options=row["options"],
            target=served[row["deliver_to"]],
        )
        for row in rows
        if row["deliver_to"] in served
    }


async def _all(layer: Switchboard, query: str) -> list[dict[str, Any]]:
    """Every row of a view that has a `name`, a page at a time."""
    rows: list[dict[str, Any]] = []
    after = ""
    while True:
        [page] = await layer.run_statement(f"{query} WHERE name > '{after}' ORDER BY name")
        rows += page["rows"]
        if not page["truncated"]:
            return rows
        after = rows[-1]["name"]


class _Tunnel:
    """The consume loop of one subscription."""

    def __init__(
        self,
        layer: Switchboard,
        deliver: Deliver,
        subscription: Subscription,
        concurrency: int,
        lease: float,
    ) -> None:
        self.layer = layer
        self.deliver = deliver
        self.subscription = subscription
        self.concurrency = concurrency
        self.lease = lease
        self.closing = False
        self.deliveries: set[asyncio.Task[None]] = set()

    def stop(self) -> None:
        """Takes no more, and gives back what's being delivered."""
        self.closing = True
        for delivery in self.deliveries:
            delivery.cancel()

    async def run(self) -> None:
        while not self.closing:
            free = self.concurrency - len(self.deliveries)
            if free == 0:
                await asyncio.wait(self.deliveries, return_when=asyncio.FIRST_COMPLETED)
                continue
            name = self.subscription.name
            asked = asyncio.get_running_loop().time()
            try:
                leases = await self.layer.take(
                    name, limit=min(free, 100), lease=self.lease, wait=WAIT
                )
            except (httpx.HTTPError, Refused) as error:
                logger.warning("couldn't take from %s: %r", name, error)
                await asyncio.sleep(RECHECK)
                continue
            for lease in leases:
                if self.closing:
                    await self._give_back(lease)
                    continue
                delivery = asyncio.create_task(self._handle(lease, asked + self.lease))
                self.deliveries.add(delivery)
                delivery.add_done_callback(self.deliveries.discard)
        await asyncio.gather(*self.deliveries, return_exceptions=True)

    async def _handle(self, lease: Lease, until: float) -> None:
        subscription = self.subscription
        name = f"{subscription.name} {lease.key!r}"
        try:
            async with asyncio.timeout_at(until) as held:
                extending = asyncio.create_task(self._extend(lease, held))
                try:
                    settle = partial(self.layer.ack, lease)
                    try:
                        await self.deliver(subscription, lease)
                    except Exception as error:
                        logger.warning("%s failed", name, exc_info=True)
                        problem = f"{type(error).__name__}: {error}"
                        settle = partial(self.layer.release, lease, problem)
                    await self._settle(settle)
                finally:
                    extending.cancel()
        except TimeoutError:
            logger.warning("%s: the lease was lost, so the delivery stopped", name)
        except asyncio.CancelledError:
            await self._give_back(lease)
            raise

    async def _extend(self, lease: Lease, held: asyncio.Timeout) -> None:
        """Keeps the lease while its delivery runs. `held` cancels the delivery if it's lost."""
        clock = asyncio.get_running_loop()
        while True:
            await asyncio.sleep(self.lease / 3)
            asked = clock.time()
            try:
                await self.layer.extend(lease, self.lease)
                until = asked + self.lease
            except httpx.HTTPError:
                continue  # `held` still has the old deadline.
            except LeaseEnded:
                until = clock.time()
            if held.expired():
                return
            held.reschedule(until)

    async def _settle(self, call: Callable[[], Awaitable[None]]) -> None:
        """Acks or releases. The caller's deadline bounds the retries."""
        while True:
            try:
                return await call()
            except LeaseEnded:
                return  # Such as when an earlier try got through, but its answer didn't.
            except httpx.HTTPError:
                await asyncio.sleep(RECHECK)

    async def _give_back(self, lease: Lease) -> None:
        try:
            await self.layer.release(lease)
        except (httpx.HTTPError, Refused):
            pass  # It expires by itself.
