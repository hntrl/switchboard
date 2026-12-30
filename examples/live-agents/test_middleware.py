import asyncio
import logging
import subprocess
import sys
from collections.abc import AsyncIterator, Callable, Iterator
from pathlib import Path
from typing import Any

import pytest
from deepagents import create_deep_agent
from langchain_core.language_models import BaseChatModel
from langchain_core.messages import AIMessage, BaseMessage, ToolMessage
from langchain_core.outputs import ChatGeneration, ChatResult
from langchain_core.tools import tool
from langgraph.checkpoint.memory import InMemorySaver
from langgraph.types import Command, interrupt
from switchboard_sdk import Switchboard

from middleware import SwitchboardMiddleware

EXAMPLE = Path(__file__).parent
ROOT = EXAMPLE.parents[1]
SCHEMA = EXAMPLE / "schema.sql"

HELLO: Any = {"messages": [{"role": "user", "content": "hello"}]}


class Scripted(BaseChatModel):
    """Calls each tool in turn, and then says it's done."""

    calls: list[tuple[str, dict[str, Any]]] = []
    fails: bool = False

    @property
    def _llm_type(self) -> str:
        return "scripted"

    def bind_tools(self, tools: Any, **options: Any) -> Any:
        return self

    def _generate(self, messages: list[BaseMessage], *args: Any, **options: Any) -> ChatResult:
        if self.fails:
            raise RuntimeError("the model is down")
        turn = sum(isinstance(message, ToolMessage) for message in messages)
        calls = [
            {"name": name, "args": arguments, "id": f"call-{turn}"}
            for name, arguments in self.calls[turn : turn + 1]
        ]
        answer = AIMessage("" if calls else "done", tool_calls=calls)
        return ChatResult(generations=[ChatGeneration(message=answer)])


def delegate(to: str) -> tuple[str, dict[str, Any]]:
    return "task", {"description": "look it up", "subagent_type": to}


def helper(name: str, **options: Any) -> Any:
    return {"name": name, "description": "Helps.", "system_prompt": "Help.", **options}


@pytest.fixture
def url(request: pytest.FixtureRequest) -> Iterator[str]:
    """A server on a fresh log. `cargo xtask sdks` builds it."""
    database = "swb_agents_" + request.node.name[:45].lower()
    with subprocess.Popen(
        [ROOT / "target/debug/serve", database],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as server:
        assert server.stdin and server.stdout
        yield server.stdout.readline().strip()
        server.stdin.close()


@pytest.fixture
async def layer(url: str) -> AsyncIterator[Switchboard]:
    async with Switchboard(url) as layer:
        await layer.run_statement(SCHEMA.read_text())
        yield layer


@pytest.fixture
def agent(layer: Switchboard, url: str) -> Callable[..., Any]:
    def create(model: Scripted, **options: Any) -> Any:
        return create_deep_agent(
            model, name="lead", middleware=[SwitchboardMiddleware(url)], **options
        )

    return create


async def runs(layer: Switchboard) -> list[tuple[str, str]]:
    """The agent and status of each run, oldest first, once the projection has every event."""
    [last] = await layer.select("SELECT _position FROM log ORDER BY _position DESC LIMIT 1")
    rows = await layer.select(
        f"SELECT * FROM agent_runs WITH (MIN_POSITION = {last['_position']}) ORDER BY started_at"
    )
    for row in rows:
        assert (row["finished_at"] is None) == (row["status"] == "running")
    return [(row["agent"], row["status"]) for row in rows]


async def count(layer: Switchboard) -> int:
    [row] = await layer.select("SELECT count(*) AS n FROM agent.deepagents.*")
    return int(row["n"])


async def test_each_run_starts_and_finishes(agent: Any, layer: Switchboard) -> None:
    seen: list[list[tuple[str, str]]] = []

    @tool
    async def look() -> str:
        """Look at the runs."""
        seen.append(await runs(layer))
        return "ok"

    lead = agent(Scripted(calls=[("look", {})]), tools=[look])
    await lead.ainvoke(HELLO)
    await lead.ainvoke(HELLO)
    assert seen == [[("lead", "running")], [("lead", "succeeded"), ("lead", "running")]]
    assert await runs(layer) == [("lead", "succeeded")] * 2


async def test_without_async(agent: Any, layer: Switchboard) -> None:
    lead = agent(Scripted(calls=[delegate("general-purpose")]))
    # In a thread with an event loop running, as in a notebook, and in one without.
    lead.invoke(HELLO)
    await asyncio.to_thread(lead.invoke, HELLO)
    assert await runs(layer) == [("lead", "succeeded"), ("general-purpose", "succeeded")] * 2


async def test_a_subagent_has_its_parents_run_id(agent: Any, layer: Switchboard) -> None:
    @tool
    async def look() -> str:
        """Look at the runs."""
        assert await runs(layer) == [("lead", "running"), ("O'Hara", "running")]
        return "ok"

    subagent = helper("O'Hara", model=Scripted(calls=[("look", {})]), tools=[look])
    lead = agent(Scripted(calls=[delegate("O'Hara")]), subagents=[subagent])
    await lead.ainvoke(HELLO)
    [parent, child] = await layer.select("SELECT * FROM agent_runs ORDER BY started_at")
    assert parent["parent_run_id"] is None
    assert child["parent_run_id"] == parent["run_id"]
    assert await runs(layer) == [("lead", "succeeded"), ("O'Hara", "succeeded")]


async def test_a_subagent_with_the_middleware_counts_once(
    agent: Any, layer: Switchboard, url: str
) -> None:
    # A fork inherits its parent's middleware and state.
    listed = helper("listed", middleware=[SwitchboardMiddleware(url)])
    fork = helper("fork", mode="fork", model=Scripted(fails=True))
    lead = agent(Scripted(calls=[delegate("listed"), delegate("fork")]), subagents=[listed, fork])
    with pytest.raises(RuntimeError):
        await lead.ainvoke(HELLO)
    assert await runs(layer) == [("lead", "failed"), ("listed", "succeeded"), ("fork", "failed")]
    assert await count(layer) == 6


@pytest.mark.parametrize("is_async", [True, False])
async def test_a_failure(agent: Any, layer: Switchboard, is_async: bool) -> None:
    @tool
    def explode() -> str:
        """Explode."""
        raise RuntimeError("boom")

    broken = [
        agent(Scripted(fails=True)),
        agent(Scripted(calls=[("explode", {})]), tools=[explode]),
        agent(
            Scripted(calls=[delegate("broken")]),
            subagents=[helper("broken", model=Scripted(fails=True))],
        ),
    ]
    for lead in broken:
        with pytest.raises(RuntimeError):
            await (lead.ainvoke(HELLO) if is_async else asyncio.to_thread(lead.invoke, HELLO))
    failed = ("lead", "failed")
    assert await runs(layer) == [failed, failed, failed, ("broken", "failed")]


async def test_a_cancelled_run_failed(agent: Any, layer: Switchboard) -> None:
    started = asyncio.Event()

    @tool
    async def hang() -> str:
        """Hang."""
        started.set()
        await asyncio.sleep(60)
        return "ok"

    subagent = helper("slow", model=Scripted(calls=[("hang", {})]), tools=[hang])
    lead = agent(Scripted(calls=[delegate("slow")]), subagents=[subagent])
    running = asyncio.create_task(lead.ainvoke(HELLO))
    await started.wait()
    running.cancel()
    with pytest.raises(asyncio.CancelledError):
        await running
    assert await runs(layer) == [("lead", "failed"), ("slow", "failed")]


async def test_a_resumed_run_counts_once(agent: Any, layer: Switchboard) -> None:
    @tool
    def ask() -> str:
        """Ask a person."""
        return str(interrupt("ok?"))

    subagent = helper("asker", model=Scripted(calls=[("ask", {})]), tools=[ask])
    model = Scripted(calls=[delegate("asker"), ("ask", {})])
    options: Any = {"tools": [ask], "subagents": [subagent], "checkpointer": InMemorySaver()}
    thread: Any = {"configurable": {"thread_id": "1"}}
    await agent(model, **options).ainvoke(HELLO, thread)
    assert await runs(layer) == [("lead", "running"), ("asker", "running")]
    # Another process would have an agent of its own.
    await agent(model, **options).ainvoke(Command(resume="yes"), thread)
    assert await runs(layer) == [("lead", "running"), ("asker", "succeeded")]
    await agent(model, **options).ainvoke(Command(resume="yes"), thread)
    assert await runs(layer) == [("lead", "succeeded"), ("asker", "succeeded")]
    assert await count(layer) == 4


async def test_a_retried_run_counts_once(agent: Any, layer: Switchboard) -> None:
    model = Scripted(fails=True)
    lead = agent(model, checkpointer=InMemorySaver())
    thread: Any = {"configurable": {"thread_id": "1"}}
    with pytest.raises(RuntimeError):
        await lead.ainvoke(HELLO, thread)
    assert await runs(layer) == [("lead", "failed")]
    model.fails = False
    await lead.ainvoke(None, thread)
    assert await runs(layer) == [("lead", "succeeded")]


async def test_the_agent_runs_without_switchboard(caplog: pytest.LogCaptureFixture) -> None:
    lead = create_deep_agent(
        Scripted(calls=[delegate("general-purpose")]),
        middleware=[SwitchboardMiddleware("http://127.0.0.1:1")],
    )
    with caplog.at_level(logging.WARNING, "middleware"):
        result = await lead.ainvoke(HELLO)
        assert lead.invoke(HELLO)["messages"][-1].text == "done"
    assert result["messages"][-1].text == "done"
    assert len(caplog.records) == 8


def test_the_guide_has_the_examples_sql() -> None:
    guide = (ROOT / "docs/guide/live-agent-cards.md").read_text()
    assert all(statement in guide for statement in SCHEMA.read_text().split("\n\n"))


async def test_the_example(url: str) -> None:
    command: list[Any] = [sys.executable, EXAMPLE / "agents.py", "--url", url, "--pace", "0.01"]
    for _ in range(2):
        example = await asyncio.create_subprocess_exec(*command)
        assert await example.wait() == 0
    async with Switchboard(url) as layer:
        ended = await runs(layer)
    assert len(ended) == 14
    assert ended.count(("flaky-tests", "failed")) == 2
    assert sum(status == "succeeded" for _, status in ended) == 12
