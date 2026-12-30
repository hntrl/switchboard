"""Stand-ins for what the example talks to: a deployment, Slack and GitHub."""

import asyncio
import json
import os
from collections.abc import AsyncIterator, Awaitable, Callable
from contextlib import asynccontextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, cast
from uuid import UUID, uuid4

import uvicorn
from langchain.agents import create_agent
from langchain.agents.middleware import ModelRequest, ModelResponse, wrap_model_call
from langchain_core.language_models import FakeListChatModel
from langchain_core.messages import AIMessage
from langgraph.checkpoint.memory import InMemorySaver
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route
from starlette.types import ASGIApp

from channels.switchboard import channel
from middleware import Record

EXAMPLE = Path(__file__).parents[1]
PAGE = 100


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


async def until[T](what: str, check: Callable[[], T | None]) -> T:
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


@dataclass
class Started:
    """A run that a delivery started."""

    id: str
    thread: str
    """Its thread's id on the deployment, which isn't its name."""
    given: dict[str, Any]
    metadata: dict[str, Any]
    channel: dict[str, Any]
    status: str = "running"

    @property
    def prompt(self) -> str:
        return str(self.given["messages"][0]["content"])

    @property
    def switchboard(self) -> dict[str, Any]:
        return cast(dict[str, Any], self.given["switchboard"])


@dataclass
class Deployment:
    """A deployment with the real channel for Switchboard, and an agent with a script for a model.

    What it stands in for is the Agent Server, which has the threads and runs. The model says "ok",
    unless `answers` has a text that's in its prompt.
    """

    runs: list[Started] = field(default_factory=list)
    answers: dict[str, str | Exception] = field(default_factory=dict)
    crashes: set[str] = field(default_factory=set)
    """The runs whose prompt has one of these end before the agent starts."""
    held: asyncio.Event = field(default_factory=asyncio.Event)
    """Runs end only while it's set."""
    lost: int = 0
    """How many answers to deliveries still get lost."""
    posts: int = 0

    def __post_init__(self) -> None:
        self.held.set()

        @wrap_model_call
        async def script(
            request: ModelRequest[Any], _: Callable[..., Awaitable[ModelResponse[Any]]]
        ) -> AIMessage:
            prompt = request.messages[-1].text
            answer = next((self.answers[text] for text in self.answers if text in prompt), "ok")
            if isinstance(answer, Exception):
                raise answer
            return AIMessage(answer)

        middleware: list[Any] = [Record(), script]
        self._agent: Any = create_agent(
            FakeListChatModel(responses=[""]),
            middleware=middleware,
            checkpointer=InMemorySaver(),
        )
        self._running: dict[str, asyncio.Task[None]] = {}

    async def invoke(self, thread: str, given: dict[str, Any], run: str) -> str:
        """Runs the agent, and gives its final message."""
        config = {"configurable": {"thread_id": thread}, "run_id": UUID(run)}
        ended = await self._agent.ainvoke(given, config)
        return str(ended["messages"][-1].text)

    async def run(self, text: str) -> Started:
        """The run whose prompt has `text`, once there's one."""
        return await until(
            f"a run about {text}", lambda: next((r for r in self.runs if text in r.prompt), None)
        )

    async def quiet(self) -> None:
        """Waits until its runs are over. What they sent may still be on its way."""
        while self._running:
            await asyncio.wait(self._running.values())

    async def _work(self, run: Started) -> None:
        try:
            await self.held.wait()
            if any(text in run.prompt for text in self.crashes):
                raise RuntimeError("out of memory")
            said = await self.invoke(run.thread, run.given, run.id)
            # What Managed Deep Agents does as a run ends.
            if run.channel.get("reply", "auto") == "auto" and channel.post:
                message: Any = {"type": "content", "content": said}
                await channel.post(message | {"target": run.channel["target"]})
            run.status = "success"
        except Exception:
            # A failed run is what some tests are for.
            run.status = "error"
        finally:
            del self._running[run.id]

    def _on(self, thread: str) -> list[Started]:
        return [run for run in self.runs if run.thread == thread]

    def app(self) -> Starlette:
        async def deliver(request: Request) -> Response:
            self.posts += 1
            body = await request.body()
            context: Any = {"name": "switchboard", "request": request, "raw_body": body}
            answer: Response = await channel.events(context)
            if self.lost:
                self.lost -= 1
                return Response(status_code=502)
            return answer

        async def thread(request: Request) -> Response:
            id = request.path_params.get("thread") or (await request.json())["thread_id"]
            if request.method == "GET" and not self._on(id):
                return Response(status_code=404)
            busy = any(run.id in self._running for run in self._on(id))
            status = "busy" if busy else "idle"
            return JSONResponse({"thread_id": id, "metadata": {}, "status": status})

        async def list_runs(request: Request) -> Response:
            runs = self._on(request.path_params["thread"])
            return JSONResponse([{"run_id": r.id, "metadata": r.metadata} for r in runs])

        async def create_run(request: Request) -> Response:
            thread, body = request.path_params["thread"], await request.json()
            if any(run.id in self._running for run in self._on(thread)):
                assert body["multitask_strategy"] == "reject"
                return Response(status_code=409)
            sender = body["context"]["mda_channel"]
            run = Started(str(uuid4()), thread, body["input"], body["metadata"], sender)
            self.runs.append(run)
            self._running[run.id] = asyncio.create_task(self._work(run))
            return JSONResponse({"run_id": run.id, "thread_id": thread})

        async def get_run(request: Request) -> Response:
            [run] = [run for run in self.runs if run.id == request.path_params["run"]]
            return JSONResponse({"run_id": run.id, "status": run.status})

        async def join_run(request: Request) -> Response:
            if running := self._running.get(request.path_params["run"]):
                await asyncio.wait([running])
            return JSONResponse({})

        return Starlette(
            routes=[
                Route("/channels/switchboard/events", deliver, methods=["POST"]),
                Route("/threads", thread, methods=["POST"]),
                Route("/threads/{thread}", thread, methods=["GET", "PATCH"]),
                Route("/threads/{thread}/runs", list_runs, methods=["GET"]),
                Route("/threads/{thread}/runs", create_run, methods=["POST"]),
                Route("/threads/{thread}/runs/{run}", get_run, methods=["GET"]),
                Route("/threads/{thread}/runs/{run}/join", join_run, methods=["GET"]),
            ]
        )


@dataclass
class FakeSlack:
    """Slack's Web API. Each thread it starts is 300.1."""

    calls: list[tuple[str, dict[str, Any]]] = field(default_factory=list)

    async def said(self, text: str) -> str:
        """The message that has `text`, once it's posted: its place and all of it."""
        body = await until(
            f"a post about {text}",
            lambda: next((body for _, body in self.calls if text in body.get("text", "")), None),
        )
        return f"slack:{body['channel']}:{body.get('thread_ts', '')} {body['text']}"

    def app(self) -> Starlette:
        async def answer(request: Request) -> Response:
            json = request.headers.get("content-type", "").startswith("application/json")
            body = await request.json() if json else dict(request.query_params)
            assert request.headers["authorization"] == "Bearer token"
            self.calls.append((request.path_params["method"], body))
            refusals = {"unknown": "invalid_name", "eyes": "already_reacted"}
            if refused := refusals.get(body.get("name", "")):
                return JSONResponse({"ok": False, "error": refused})
            return JSONResponse({"ok": True, "channel": body["channel"], "ts": "300.1"})

        return Starlette(routes=[Route("/{method}", answer, methods=["POST"])])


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
