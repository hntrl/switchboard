"""Stand-ins for what the example talks to: a deployment, Slack and GitHub."""

import asyncio
import json
import os
from collections import defaultdict
from collections.abc import AsyncIterator, Awaitable, Callable
from contextlib import asynccontextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, TypeVar
from uuid import NAMESPACE_URL, uuid5

import uvicorn
from langchain.agents import create_agent
from langchain.agents.middleware import ModelRequest, ModelResponse, wrap_model_call
from langchain_core.language_models import FakeListChatModel
from langchain_core.messages import AIMessage
from langgraph.checkpoint.memory import InMemorySaver
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route, WebSocketRoute
from starlette.types import ASGIApp
from starlette.websockets import WebSocket, WebSocketDisconnect

from middleware import Reply

EXAMPLE = Path(__file__).parents[1]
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


async def command(name: str, *args: str, **env: str) -> str:
    """Runs one of the board skill's commands, and gives what it printed."""
    process = await asyncio.create_subprocess_exec(
        EXAMPLE / "skills/board/scripts" / name,
        *args,
        env={**os.environ, **env},
        stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    printed, failed = await process.communicate()
    if process.returncode:
        raise CommandFailed(failed.decode())
    return printed.decode().strip()


class CommandFailed(Exception):
    pass


@dataclass(frozen=True)
class Started:
    """A run that the worker started: its thread's id, and its input."""

    id: str
    prompt: str
    switchboard: dict[str, Any]


@dataclass
class Deployment:
    """A LangGraph deployment of an agent with the real reply middleware, and a script for a model.

    The model says "ok", unless `answers` has a text that's in its prompt.
    """

    runs: list[Started] = field(default_factory=list)
    answers: dict[str, str | Exception] = field(default_factory=dict)
    refused: list[str] = field(default_factory=list)
    """Texts in the prompts of runs that it won't take."""

    def __post_init__(self) -> None:
        @wrap_model_call
        async def script(
            request: ModelRequest[Any], _: Callable[..., Awaitable[ModelResponse[Any]]]
        ) -> AIMessage:
            prompt = request.messages[-1].text
            answer = next((self.answers[text] for text in self.answers if text in prompt), "ok")
            if isinstance(answer, Exception):
                raise answer
            return AIMessage(answer)

        middleware: list[Any] = [Reply(), script]
        self._agent: Any = create_agent(
            FakeListChatModel(responses=[""]),
            middleware=middleware,
            checkpointer=InMemorySaver(),
        )
        self._lanes: dict[str, asyncio.Lock] = defaultdict(asyncio.Lock)
        self._running: set[asyncio.Task[None]] = set()

    async def invoke(self, thread: str, given: dict[str, Any], run: str) -> None:
        async with self._lanes[thread]:
            config = {"configurable": {"thread_id": thread}, "run_id": uuid5(NAMESPACE_URL, run)}
            await self._agent.ainvoke(given, config)

    async def run(self, text: str) -> Started:
        """The run whose prompt has `text`, once there's one."""
        return await until(
            f"a run about {text}", lambda: next((r for r in self.runs if text in r.prompt), None)
        )

    async def quiet(self) -> None:
        """Waits until its runs are over. What they sent may still be on its way."""
        while self._running:
            await asyncio.wait(self._running)

    def app(self) -> Starlette:
        async def create_thread(request: Request) -> Response:
            return JSONResponse({"thread_id": (await request.json())["thread_id"], "metadata": {}})

        async def list_runs(request: Request) -> Response:
            return JSONResponse([])

        async def get_run(request: Request) -> Response:
            run = request.path_params["run"]
            going = any(task.get_name() == run for task in self._running)
            return JSONResponse({"run_id": run, "status": "running" if going else "success"})

        async def create_run(request: Request) -> Response:
            thread, body = request.path_params["thread"], await request.json()
            prompt = body["input"]["messages"][0]["content"]
            if any(text in prompt for text in self.refused):
                return JSONResponse({"detail": "refused"}, 422)
            self.runs.append(Started(thread, prompt, body["input"]["switchboard"]))
            run = f"run-{len(self.runs)}"
            running = asyncio.create_task(self.invoke(thread, body["input"], run), name=run)
            self._running.add(running)
            running.add_done_callback(self._ended)
            return JSONResponse({"run_id": run, "thread_id": thread})

        return Starlette(
            routes=[
                Route("/threads", create_thread, methods=["POST"]),
                Route("/threads/{thread}/runs", list_runs, methods=["GET"]),
                Route("/threads/{thread}/runs", create_run, methods=["POST"]),
                Route("/threads/{thread}/runs/{run}", get_run, methods=["GET"]),
            ]
        )

    def _ended(self, run: asyncio.Task[None]) -> None:
        self._running.discard(run)
        # A failed run is what some tests are for.
        if not run.cancelled():
            run.exception()


@dataclass
class FakeSlack:
    """Slack's Socket Mode."""

    acknowledged: list[str] = field(default_factory=list)
    sockets: list[WebSocket] = field(default_factory=list)
    url: str = ""

    async def send(self, ts: str, text: str, envelope: str = "", **more: Any) -> None:
        """Delivers a message on the newest connection, and waits until it's acknowledged."""
        envelope = envelope or f"envelope-{ts}"
        event = {"type": "message", "channel": "C0HANDLER", "user": "U0OWNER", "ts": ts}
        payload = {
            "authorizations": [{"user_id": "U0HANDLER"}],
            "event": {**event, "text": text, "channel_type": "channel", **more},
        }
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
