from pathlib import Path
from types import SimpleNamespace
from typing import Any

import httpx
import pytest
from deepagents.backends import LocalShellBackend
from langchain_core.messages import ToolMessage
from langgraph.errors import GraphInterrupt
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import Response
from starlette.routing import Route
from switchboard_sdk import Switchboard

from middleware import Commands, NoSubagents, Record, owner_only
from proxy import proxy

from .stand_ins import served

RUN = {"thread": "slack:C0HANDLER:1.1", "event": "event-1", "reply_to": None}


def tool_call(name: str, args: dict[str, Any], run: str = "run-1", **runtime: Any) -> Any:
    return SimpleNamespace(
        tool_call={"name": name, "args": args, "id": "call-1"},
        state={"switchboard": RUN},
        runtime=SimpleNamespace(execution_info=SimpleNamespace(run_id=run), **runtime),
    )


async def ran(_: Any) -> ToolMessage:
    return ToolMessage("ran", tool_call_id="call-1")


async def test_only_the_owner_and_the_channels_start_a_run(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("OWNER_LANGSMITH_USER_ID", "owner")

    def start(principal: str | None, source: str | None = "http") -> None:
        info = SimpleNamespace(
            principal=principal and SimpleNamespace(id=principal),
            source=source and SimpleNamespace(provider=source),
        )
        runtime: Any = SimpleNamespace(server_info=info)
        owner_only.before_agent({"messages": []}, runtime)

    start("langsmith:user:owner")
    start("U0OWNER", "slack")
    start("switchboard", "switchboard")
    for principal, source in (
        (None, None),
        ("langsmith:user:someone", "http"),
        ("switchboard", "http"),
        ("someone", "studio"),
    ):
        with pytest.raises(PermissionError):
            start(principal, source)


async def test_there_are_no_subagents() -> None:
    offered: list[Any] = []

    class Model(SimpleNamespace):
        def override(self, tools: list[Any]) -> "Model":
            return Model(tools=tools)

    async def model(request: Any) -> Any:
        offered.extend(tool.name for tool in request.tools)

    names = ("task", "start_async_task", "execute")
    tools = [SimpleNamespace(name=name) for name in names]
    request: Any = Model(tools=tools)
    await NoSubagents().awrap_model_call(request, model)
    assert offered == ["execute"]
    answer = await NoSubagents().awrap_tool_call(tool_call("task", {}), ran)
    assert isinstance(answer, ToolMessage) and "shell command" in answer.text
    answer = await NoSubagents().awrap_tool_call(tool_call("execute", {}), ran)
    assert isinstance(answer, ToolMessage) and answer.text == "ran"


async def test_an_interrupt_is_no_failure(layer: Switchboard) -> None:
    async def model(_: Any) -> Any:
        raise GraphInterrupt

    request = tool_call("", {})
    request.state["switchboard"] = RUN | {"reply_to": "task:asked"}
    with pytest.raises(GraphInterrupt):
        await Record().awrap_model_call(request, model)
    assert not await layer.select("SELECT _id FROM thread.run_ended")


async def test_the_commands_get_through_the_proxy_and_nothing_else_does(
    layer: Switchboard, url: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    home, bin = tmp_path / "home", tmp_path / "bin"
    # A sandbox that's this machine.
    sandbox = LocalShellBackend(virtual_mode=False, env={"PATH": f"{bin}:/usr/bin:/bin"})
    commands = Commands(str(home), str(bin))

    async def shell(command: str, run: str = "run-1") -> str:
        async def execute(request: Any) -> ToolMessage:
            done = await sandbox.aexecute(request.tool_call["args"]["command"])
            assert done.exit_code == 0, done.output
            return ToolMessage(done.output, tool_call_id="call-1")

        call = tool_call("execute", {"command": command}, run, backend=sandbox)
        answer = await commands.awrap_tool_call(call, execute)
        assert isinstance(answer, ToolMessage)
        return answer.text

    async with served(proxy(url, "secret")) as behind, httpx.AsyncClient(base_url=behind) as http:

        async def with_token(request: Request) -> Response:
            """What a sandbox's own proxy does."""
            kept = ("accept", "content-type")
            headers = {name: request.headers[name] for name in kept}
            headers["authorization"] = "Bearer secret"
            answer = await http.post("/mcp", content=await request.body(), headers=headers)
            return Response(answer.content, answer.status_code)

        outside = Starlette(routes=[Route("/mcp", with_token, methods=["POST"])])
        async with served(outside) as reached:
            monkeypatch.setenv("SWITCHBOARD_URL", reached)
            await shell("task new 'It works' --id works")
            assert '"title": "It works"' in await shell("task show works")
            await shell("watch list --for works")
            # Another run on the thread has them installed again.
            assert "slack:C0HANDLER:1.1" in await shell("task show works", "run-2")

        wrong = await http.post("/mcp", headers={"authorization": "Bearer wrong"})
        assert wrong.status_code == 401
        other = await http.post("/other", headers={"authorization": "Bearer secret"})
        assert other.status_code == 404


async def test_a_sandbox_that_cant_have_the_commands_says_so(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.delenv("SWITCHBOARD_URL", raising=False)
    sandbox = LocalShellBackend(virtual_mode=False)
    call = tool_call("execute", {"command": "true"}, backend=sandbox)
    answer = await Commands(str(tmp_path), str(tmp_path)).awrap_tool_call(call, ran)
    assert isinstance(answer, ToolMessage) and "SWITCHBOARD_URL" in answer.text
