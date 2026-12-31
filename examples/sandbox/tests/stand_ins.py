"""Stand-ins for Slack and GitHub."""

import asyncio
import json
from collections.abc import AsyncIterator, Callable
from contextlib import asynccontextmanager
from dataclasses import dataclass, field
from typing import Any, TypeVar

import uvicorn
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route, WebSocketRoute
from starlette.types import ASGIApp
from starlette.websockets import WebSocket, WebSocketDisconnect

PAGE = 100

T = TypeVar("T")


@asynccontextmanager
async def served(app: ASGIApp, port: int = 0) -> AsyncIterator[str]:
    """Serves `app` on loopback, and gives its URL."""
    server = uvicorn.Server(uvicorn.Config(app, port=port, log_level="error"))
    serving = asyncio.create_task(server.serve())
    await until("the server", lambda: server.started)
    try:
        yield f"http://127.0.0.1:{server.servers[0].sockets[0].getsockname()[1]}"
    finally:
        server.should_exit = True
        await serving


async def until(what: str, check: Callable[[], T | None]) -> T:
    """Waits until `check` gives something."""
    try:
        async with asyncio.timeout(20):
            while not (value := check()):
                await asyncio.sleep(0.02)
            return value
    except TimeoutError:
        raise AssertionError(f"gave up waiting for {what}") from None


@dataclass
class FakeSlack:
    """Slack's Socket Mode, which the bridge reads."""

    acknowledged: list[str] = field(default_factory=list)
    sockets: list[WebSocket] = field(default_factory=list)

    async def send(self, ts: str, text: str, envelope: str = "", **more: Any) -> None:
        """Delivers a message on the newest connection, and waits until it's acknowledged."""
        envelope = envelope or f"envelope-{ts}"
        event = {"type": "message", "channel": "C0GENERAL", "user": "U0OWNER", "ts": ts}
        payload = {"event": {**event, "text": text, "channel_type": "channel", **more}}
        await until("a connection", lambda: self.sockets or None)
        await self.sockets[-1].send_json(
            {"type": "events_api", "envelope_id": envelope, "payload": payload}
        )
        await until("the acknowledgement", lambda: envelope in self.acknowledged)

    def app(self) -> Starlette:
        async def open_connection(request: Request) -> Response:
            if request.headers["authorization"] != "Bearer xapp-test":
                return JSONResponse({"ok": False, "error": "invalid_auth"})
            url = str(request.base_url.replace(scheme="ws"))
            return JSONResponse({"ok": True, "url": f"{url}socket"})

        async def socket(socket: WebSocket) -> None:
            await socket.accept()
            await socket.send_json({"type": "hello"})
            self.sockets.append(socket)
            try:
                while True:
                    self.acknowledged.append((await socket.receive_json())["envelope_id"])
            except WebSocketDisconnect:
                pass

        return Starlette(
            routes=[
                Route("/apps.connections.open", open_connection, methods=["POST"]),
                WebSocketRoute("/socket", socket),
            ]
        )


@dataclass
class FakeGitHub:
    """GitHub, with one pull request, acme/app#7."""

    timeline: list[dict[str, Any]] = field(default_factory=list)
    checks: list[dict[str, Any]] = field(default_factory=list)
    merged_at: str | None = None
    is_down: bool = False
    not_modified: int = 0
    url: str = ""

    def app(self) -> Starlette:
        return Starlette(routes=[Route("/{path:path}", self._answer)])

    async def _answer(self, request: Request) -> Response:
        if self.is_down:
            return Response(status_code=500)
        page = int(request.query_params.get("page", 1))
        body, pages = self._body(request.url.path, page)
        etag = f'"{hash(json.dumps(body))}"'
        if request.headers.get("if-none-match") == etag:
            self.not_modified += 1
            return Response(status_code=304)
        others: dict[str, int] = {}
        if page > 1:
            others |= {"prev": page - 1, "first": 1}
        if page < pages:
            others |= {"next": page + 1, "last": pages}
        links = [
            f'<{request.url.include_query_params(page=number)}>; rel="{rel}"'
            for rel, number in others.items()
        ]
        headers = {"etag": etag, **({"link": ", ".join(links)} if links else {})}
        return JSONResponse(body, headers=headers)

    def _body(self, path: str, page: int) -> tuple[Any, int]:
        match path:
            case "/search/issues":
                pull = {
                    "html_url": "https://github.com/acme/app/pull/7",
                    "number": 7,
                    "pull_request": {"merged_at": self.merged_at},
                    "repository_url": "https://api.github.com/repos/acme/app",
                    "title": "Fix it",
                    "user": {"login": "owner"},
                }
                return {"items": [pull]}, 1
            case "/repos/acme/app/issues/7/timeline":
                items = self.timeline[(page - 1) * PAGE : page * PAGE]
                return items, -(-len(self.timeline) // PAGE)
            case "/repos/acme/app/pulls/7":
                return {"head": {"sha": "abc"}}, 1
            case _:
                return {"check_runs": self.checks}, 1
