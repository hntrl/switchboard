import os
import socket
from dataclasses import dataclass
from types import TracebackType
from typing import Any, Literal, Self, TypedDict
from uuid import uuid4

import httpx

LEASE_ENDED = -32001


class Refused(Exception):
    """The layer refused a call."""


class LeaseEnded(Refused):
    """The lease isn't this worker's any more, so its key may be with another one."""


class StatementFailed(Exception):
    """A statement failed. The ones before it in the same text took effect."""


@dataclass(frozen=True)
class Lease:
    """A key that's this worker's until it's acked or `leased_until`, and what to deliver for it."""

    id: str
    token: str
    """For the run this delivery starts: see `Switchboard.mcp`."""
    key: str
    origin: str
    """The subscription the key belongs to. It's another one after `DELIVER TO CURRENT`."""
    options: dict[str, Any]
    """What the subscription's `WITH` comes to for these events, and defaults for the rest."""
    attempt: int
    leased_until: str
    positions: list[int]
    """Where each event is in the log. A redelivery starts with the same ones."""
    events: list[dict[str, Any]]


class McpServer(TypedDict):
    """An MCP server, as harnesses take it."""

    type: Literal["http"]
    url: str
    headers: dict[str, str]


class Switchboard:
    """A connection to the layer.

    `worker` is the name `system.keys` shows for a leased key, so each process needs its own.
    """

    def __init__(self, url: str = "http://127.0.0.1:7922", *, worker: str | None = None) -> None:
        self.worker = worker or f"{socket.gethostname()}-{os.getpid()}-{uuid4().hex[:8]}"
        self._http = httpx.AsyncClient(
            base_url=url,
            headers={
                "Switchboard-Caller": self.worker,
                "Accept": "application/json, text/event-stream",
            },
            # `take` holds the request open for up to 30 seconds.
            timeout=60,
        )

    async def __aenter__(self) -> Self:
        return self

    async def __aexit__(
        self,
        kind: type[BaseException] | None,
        error: BaseException | None,
        trace: TracebackType | None,
    ) -> None:
        await self.close()

    async def close(self) -> None:
        await self._http.aclose()

    def mcp(self, *, token: str) -> McpServer:
        """The layer's MCP server for one run, to mount in the harness. `token` is the lease's.

        What the run writes through it says which events it's in response to, and
        `DELIVER TO CURRENT` comes back to its key.
        """
        url = str(self._http.base_url.join("/mcp"))
        return {"type": "http", "url": url, "headers": {"Switchboard-Token": token}}

    async def run_statement(self, sql: str) -> list[dict[str, Any]]:
        """Runs statements, and returns the result of each."""
        answer = await self._call(
            "/mcp",
            "tools/call",
            {"name": "run_statement", "arguments": {"sql": sql}},
        )
        if answer["isError"]:
            raise StatementFailed(answer["content"][0]["text"])
        results: list[dict[str, Any]] = answer["structuredContent"]["results"]
        return results

    async def select(self, sql: str) -> list[dict[str, Any]]:
        """Runs one query, and returns its rows."""
        [result] = await self.run_statement(sql)
        rows: list[dict[str, Any]] = result["rows"]
        return rows

    async def take(
        self, subscription: str, *, lease: float, limit: int = 1, wait: float = 0
    ) -> list[Lease]:
        """Leases up to `limit` keys for `lease` seconds, waiting up to `wait` for one."""
        answer = await self._call(
            "/worker",
            "subscriptions/take",
            {"subscription": subscription, "limit": limit, "lease": lease, "wait": wait},
        )
        return [Lease(id=taken.pop("lease"), **taken) for taken in answer["leases"]]

    async def ack(self, lease: Lease) -> None:
        """Moves the key past the lease's events, and frees it."""
        await self._call("/worker", "subscriptions/ack", {"lease": lease.id})

    async def extend(self, lease: Lease, duration: float) -> None:
        """Keeps the key for `duration` seconds from now."""
        params = {"lease": lease.id, "duration": duration}
        await self._call("/worker", "subscriptions/extend", params)

    async def release(self, lease: Lease, error: str | None = None) -> None:
        """Frees the key where it is. With an `error`, that was a failed attempt."""
        params = {"lease": lease.id, "error": error}
        await self._call("/worker", "subscriptions/release", params)

    async def _call(self, path: str, method: str, params: dict[str, Any]) -> dict[str, Any]:
        request = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
        response = await self._http.post(path, json=request)
        response.raise_for_status()
        answer = response.json()
        if error := answer.get("error"):
            refused = LeaseEnded if error["code"] == LEASE_ENDED else Refused
            raise refused(error["message"])
        result: dict[str, Any] = answer["result"]
        return result
