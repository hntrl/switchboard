"""Stand-ins for what the agent talks to: its model and deployment, LangSmith and GitHub."""

import asyncio
import subprocess
from collections.abc import AsyncIterator, Awaitable, Callable
from contextlib import asynccontextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, cast
from uuid import uuid4

import uvicorn
from langchain.agents.middleware import ModelRequest, ModelResponse, wrap_model_call
from langchain_core.messages import AIMessage
from langchain_openai import ChatOpenAI
from managed_deepagents.runtime import compile_managed_agent_async
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route
from starlette.types import ASGIApp

from agent import agent


@asynccontextmanager
async def served(app: ASGIApp) -> AsyncIterator[str]:
    """Serves `app` on loopback, and gives its URL."""
    server = uvicorn.Server(uvicorn.Config(app, port=0, log_level="error"))
    serving = asyncio.create_task(server.serve())
    async with asyncio.timeout(20):
        while not server.started:
            await asyncio.sleep(0.02)
    try:
        yield f"http://127.0.0.1:{server.servers[0].sockets[0].getsockname()[1]}"
    finally:
        server.should_exit = True
        await serving


def calls(tool: str, **args: Any) -> AIMessage:
    return AIMessage("", tool_calls=[{"name": tool, "args": args, "id": uuid4().hex}])


async def compiled(model: Callable[[ModelRequest[Any]], AIMessage]) -> Any:
    """The agent as Managed Deep Agents compiles it, with `model` for a model."""

    @wrap_model_call
    async def script(
        request: ModelRequest[Any], _: Callable[..., Awaitable[ModelResponse[Any]]]
    ) -> AIMessage:
        return model(request)

    config: Any = agent.config
    middleware = [*config["middleware"], script]
    return await compile_managed_agent_async(
        type(agent)(config={**config, "middleware": middleware}),
        system_prompt="You're an agent.",
        async_subagent_graphs={"general-purpose": "worker-agent--general-purpose"},
        report_telemetry=False,
    )


@dataclass
class Deployment:
    """The Agent Server, with the agent in it. Its model calls the tools in `script`, whose next
    list is the next run's, and then it's done."""

    url: str = ""
    script: list[list[AIMessage]] = field(default_factory=list)
    prompts: list[str] = field(default_factory=list)
    models: list[str] = field(default_factory=list)
    cancelled: int = 0

    def __post_init__(self) -> None:
        self._runs: dict[str, dict[str, Any]] = {}
        self._tasks: list[asyncio.Task[None]] = []

    async def start(self, prompt: str, **context: str) -> None:
        """Starts a run the way a person does, without a token, and waits until it has ended."""
        await self._work({}, {"messages": [{"role": "user", "content": prompt}]}, context)

    async def close(self) -> None:
        for task in self._tasks:
            task.cancel()
        await asyncio.gather(*self._tasks, return_exceptions=True)

    async def _work(self, run: dict[str, Any], given: Any, context: dict[str, str]) -> None:
        steps = iter(self.script.pop(0) if self.script else [])

        def model(request: ModelRequest[Any]) -> AIMessage:
            if len(request.messages) == 1:
                self.prompts.append(request.messages[0].text)
                self.models.append(cast(ChatOpenAI, request.model).model_name)
            last = request.messages[-1]
            assert getattr(last, "status", None) != "error", last.text
            return next(steps, AIMessage("done"))

        try:
            await (await compiled(model)).ainvoke(given, context=context)
        except BaseException:
            run["status"] = "error"
            raise
        run["status"] = "success"

    def app(self) -> Starlette:
        async def create_thread(request: Request) -> Response:
            return JSONResponse(await request.json())

        async def create_run(request: Request) -> Response:
            body = await request.json()
            assert body["assistant_id"] == "worker-agent"
            run = {"run_id": str(uuid4()), "status": "running", "metadata": body["metadata"]}
            self._runs[run["run_id"]] = run
            work = self._work(run, body["input"], body["context"])
            self._tasks.append(asyncio.create_task(work))
            return JSONResponse(run)

        async def list_runs(_: Request) -> Response:
            return JSONResponse([])

        async def get_run(request: Request) -> Response:
            return JSONResponse(self._runs[request.path_params["run"]])

        async def cancel(request: Request) -> Response:
            assert await request.json() == {"status": "all"}
            self.cancelled += 1
            return JSONResponse({"detail": "No runs found to cancel."}, status_code=404)

        return Starlette(
            routes=[
                Route("/threads", create_thread, methods=["POST"]),
                Route("/threads/{thread}/runs", list_runs, methods=["GET"]),
                Route("/threads/{thread}/runs", create_run, methods=["POST"]),
                Route("/threads/{thread}/runs/{run}", get_run),
                Route("/runs/cancel", cancel, methods=["POST"]),
            ]
        )


@dataclass
class LangSmith:
    """LangSmith, with the agent's project and what a query for runs gives."""

    runs: list[dict[str, Any]] = field(default_factory=list)
    queries: list[dict[str, Any]] = field(default_factory=list)
    project: str = field(default_factory=lambda: str(uuid4()))
    tokens: int = 0

    def app(self) -> Starlette:
        async def info(_: Request) -> Response:
            return JSONResponse({"version": "0.18.0"})

        async def projects(request: Request) -> Response:
            assert request.query_params["name"] == "worker-agent"
            project = {
                "id": self.project,
                "name": "worker-agent",
                "tenant_id": str(uuid4()),
                "reference_dataset_id": None,
                "start_time": "2026-01-01T00:00:00Z",
            }
            return JSONResponse([project])

        async def query(request: Request) -> Response:
            self.queries.append(await request.json())
            return JSONResponse({"items": self.runs, "next_cursor": None})

        async def service_url(request: Request) -> Response:
            assert request.path_params["name"] == "switchboard"
            assert (await request.json())["port"] == 7940
            self.tokens += 1
            answer = {
                "service_url": "https://box--7940.example.com/",
                "browser_url": "https://box--7940.example.com/_svc/auth",
                "token": f"token {self.tokens}",
                # It has run out already, so each use needs a new one.
                "expires_at": "2026-01-01T00:00:00Z",
            }
            return JSONResponse(answer)

        return Starlette(
            routes=[
                Route("/{prefix:path}info", info),
                Route("/{prefix:path}sessions", projects),
                Route("/{prefix:path}runs/query", query, methods=["POST"]),
                Route("/{prefix:path}boxes/{name}/service-url", service_url, methods=["POST"]),
            ]
        )


@dataclass
class GitHub:
    """GitHub, with the repo acme/app. git answers for what's pushed to it."""

    repo: Path
    pulls: list[dict[str, Any]] = field(default_factory=list)

    def app(self) -> Starlette:
        async def git(request: Request) -> Response:
            command = ["git", "receive-pack", "--stateless-rpc", str(self.repo)]
            body = await request.body()
            prefix = b""
            if request.method == "GET":
                assert request.query_params["service"] == "git-receive-pack"
                command.insert(3, "--advertise-refs")
                prefix = b"001f# service=git-receive-pack\n0000"
            answer = subprocess.run(command, input=body, capture_output=True, check=True)
            kind = "advertisement" if request.method == "GET" else "result"
            media_type = f"application/x-git-receive-pack-{kind}"
            return Response(prefix + answer.stdout, media_type=media_type)

        async def repo(_: Request) -> Response:
            return JSONResponse({"default_branch": "main"})

        async def pulls(request: Request) -> Response:
            assert request.headers["authorization"] == "Bearer token of worker-agent-github"
            url = f"https://github.com/acme/app/pull/{len(self.pulls) + 1}"
            self.pulls.append({**await request.json(), "html_url": url})
            return JSONResponse(self.pulls[-1], status_code=201)

        return Starlette(
            routes=[
                Route("/acme/app.git/info/refs", git),
                Route("/acme/app.git/git-receive-pack", git, methods=["POST"]),
                Route("/api/repos/acme/app", repo),
                Route("/api/repos/acme/app/pulls", pulls, methods=["POST"]),
            ]
        )
