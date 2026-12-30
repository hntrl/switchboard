"""MCP Events (SEP-3415) by polling: a server for each source, on the MCP SDK."""

from collections.abc import AsyncIterator, Sequence
from contextlib import AsyncExitStack, asynccontextmanager
from dataclasses import dataclass
from typing import Any, Literal, Protocol

from mcp import MCPError, Method
from mcp.server.extension import Extension, MethodBinding
from mcp.server.mcpserver import MCPServer
from mcp.server.transport_security import TransportSecuritySettings
from mcp.types import INTERNAL_ERROR, RequestParams, Result
from pydantic import Field
from starlette.applications import Starlette

from .journal import Journal

NEXT_POLL_MS = 1000
MAX_EVENTS = 100
NO_EVENT = -32_023


@dataclass(frozen=True)
class EventType:
    name: str
    description: str
    fields: dict[str, str]
    """Each field of its payload, and its JSON type."""


class Source(Protocol):
    name: str

    @property
    def events(self) -> Sequence[EventType]: ...

    async def problem(self) -> str | None:
        """Why nothing is coming in, if so."""


class Listed(Result):
    result_type: Literal["complete"] = "complete"
    events: list[dict[str, Any]]


class PollParams(RequestParams):
    name: str
    cursor: str | None = None
    max_events: int = Field(default=MAX_EVENTS, gt=0)


class Polled(Result):
    result_type: Literal["complete"] = "complete"
    events: list[dict[str, Any]]
    cursor: str
    has_more: bool
    truncated: bool
    next_poll_ms: int


LIST = Method("events/list", RequestParams, Listed)
POLL = Method("events/poll", PollParams, Polled, name_param="name")


class Events(Extension):
    identifier = "io.modelcontextprotocol/events"

    def __init__(self, journal: Journal, source: Source, next_poll_ms: int) -> None:
        self._journal = journal
        self._source = source
        self._next_poll_ms = next_poll_ms

    def methods(self) -> Sequence[MethodBinding]:
        return [LIST.server_binding(self._list), POLL.server_binding(self._poll)]

    async def _list(self, _: object, params: RequestParams) -> Listed:
        described = [
            {
                "name": event.name,
                "description": event.description,
                "delivery": ["poll"],
                "inputSchema": {"type": "object", "additionalProperties": False},
                "payloadSchema": {
                    "type": "object",
                    "properties": {
                        field: {"type": [type, "null"]} for field, type in event.fields.items()
                    },
                },
            }
            for event in self._source.events
        ]
        return Listed(events=described)

    async def _poll(self, _: object, params: PollParams) -> Polled:
        if params.name not in [event.name for event in self._source.events]:
            raise MCPError(NO_EVENT, f"there's no event {params.name}")
        limit = min(params.max_events, MAX_EVENTS)
        page = self._journal.read(self._source.name, params.name, params.cursor, limit)
        # An empty answer would look like a quiet day.
        if not page.events and (problem := await self._source.problem()):
            raise MCPError(INTERNAL_ERROR, problem)
        occurrences = [
            {
                "eventId": event.id,
                "name": event.name,
                "timestamp": event.at.isoformat(),
                "data": event.data,
                "cursor": cursor,
            }
            for cursor, event in page.events
        ]
        return Polled(
            events=occurrences,
            cursor=page.cursor,
            has_more=page.has_more,
            truncated=page.truncated,
            next_poll_ms=self._next_poll_ms,
        )


def app(journal: Journal, sources: Sequence[Source], next_poll_ms: int = NEXT_POLL_MS) -> Starlette:
    """Serves each source at its name, and has its client ask again after `next_poll_ms`."""
    # Only a web page sends an origin, and none has business here.
    security = TransportSecuritySettings(allowed_hosts=["127.0.0.1:*", "localhost:*"])
    servers = [
        MCPServer(
            f"switchboard-{source.name}", extensions=[Events(journal, source, next_poll_ms)]
        ).streamable_http_app(
            streamable_http_path=f"/{source.name}",
            json_response=True,
            stateless_http=True,
            transport_security=security,
        )
        for source in sources
    ]

    @asynccontextmanager
    async def lifespan(_: Starlette) -> AsyncIterator[None]:
        async with AsyncExitStack() as stack:
            for server in servers:
                await stack.enter_async_context(server.router.lifespan_context(server))
            yield

    return Starlette(routes=[route for each in servers for route in each.routes], lifespan=lifespan)
