"""Records when deep agents start and finish. Needs the `deepagents` extra."""

import asyncio
import logging
from collections.abc import Awaitable, Callable
from concurrent.futures import ThreadPoolExecutor
from typing import Annotated, Any, Literal, NotRequired, TypedDict
from uuid import uuid4

from langchain.agents.middleware import AgentMiddleware, AgentState, ModelRequest, ModelResponse
from langchain.agents.middleware.types import PrivateStateAttr
from langchain.tools.tool_node import ToolCallRequest
from langchain_core.messages import ToolMessage
from langgraph.config import get_config
from langgraph.errors import GraphBubbleUp
from langgraph.runtime import Runtime
from langgraph.types import Command

from ._client import Switchboard

logger = logging.getLogger("switchboard_sdk")

TIMEOUT = 5.0
"""How long an agent waits for the layer to take an event, in seconds."""


class Run(TypedDict):
    run_id: str
    agent: str
    parent_run_id: str | None


class RunState(AgentState[Any]):
    # Kept with the thread, so a run that's resumed is still the same one.
    _switchboard_run: NotRequired[Annotated[Run | None, PrivateStateAttr]]


class SwitchboardMiddleware(AgentMiddleware[RunState, Any, Any]):
    """Inserts `agent.deepagents.run_started` and `run_finished` for an agent and its subagents.

    Give it to the top-level agent, first in `middleware`. If the layer can't be reached, it logs
    that and the agent goes on.
    """

    state_schema = RunState

    def __init__(self, url: str = "http://127.0.0.1:7922") -> None:
        super().__init__()
        self.url = url

    def before_agent(self, state: RunState, runtime: Runtime[Any]) -> dict[str, Any]:
        run = _new_run(runtime)
        if run:
            self._publish(_started(run))
        return {"_switchboard_run": run}

    async def abefore_agent(self, state: RunState, runtime: Runtime[Any]) -> dict[str, Any]:
        run = _new_run(runtime)
        if run:
            await self._apublish(_started(run))
        return {"_switchboard_run": run}

    def after_agent(self, state: RunState, runtime: Runtime[Any]) -> None:
        if run := state.get("_switchboard_run"):
            self._publish(_finished(run, "succeeded"))

    async def aafter_agent(self, state: RunState, runtime: Runtime[Any]) -> None:
        if run := state.get("_switchboard_run"):
            await self._apublish(_finished(run, "succeeded"))

    # `after_agent` doesn't run when an agent fails, so these look out for that. An interrupt is an
    # exception too, but the run isn't over. A cancelled one is, and that's a `BaseException`.

    def wrap_model_call(
        self,
        request: ModelRequest[Any],
        handler: Callable[[ModelRequest[Any]], ModelResponse[Any]],
    ) -> ModelResponse[Any]:
        try:
            return handler(request)
        except GraphBubbleUp:
            raise
        except BaseException:
            if run := _run(request.state):
                self._publish(_finished(run, "failed"))
            raise

    async def awrap_model_call(
        self,
        request: ModelRequest[Any],
        handler: Callable[[ModelRequest[Any]], Awaitable[ModelResponse[Any]]],
    ) -> ModelResponse[Any]:
        try:
            return await handler(request)
        except GraphBubbleUp:
            raise
        except BaseException:
            if run := _run(request.state):
                await self._apublish(_finished(run, "failed"))
            raise

    def wrap_tool_call(
        self,
        request: ToolCallRequest,
        handler: Callable[[ToolCallRequest], ToolMessage | Command[Any]],
    ) -> ToolMessage | Command[Any]:
        run = _run(request.state)
        if not run:
            return handler(request)
        subagent = _subagent(run, request)
        if subagent:
            self._publish(_started(subagent))
        try:
            result = handler(request)
        except GraphBubbleUp:
            raise
        except BaseException:
            ended = [subagent, run] if subagent else [run]
            self._publish(*(_finished(each, "failed") for each in ended))
            raise
        if subagent:
            self._publish(_finished(subagent, "succeeded"))
        return result

    async def awrap_tool_call(
        self,
        request: ToolCallRequest,
        handler: Callable[[ToolCallRequest], Awaitable[ToolMessage | Command[Any]]],
    ) -> ToolMessage | Command[Any]:
        run = _run(request.state)
        if not run:
            return await handler(request)
        subagent = _subagent(run, request)
        if subagent:
            await self._apublish(_started(subagent))
        try:
            result = await handler(request)
        except GraphBubbleUp:
            raise
        except BaseException:
            ended = [subagent, run] if subagent else [run]
            await self._apublish(*(_finished(each, "failed") for each in ended))
            raise
        if subagent:
            await self._apublish(_finished(subagent, "succeeded"))
        return result

    def _publish(self, *inserts: str) -> None:
        # On a thread of its own, because the caller's may have an event loop running.
        with ThreadPoolExecutor(1) as pool:
            pool.submit(asyncio.run, self._apublish(*inserts)).result()

    async def _apublish(self, *inserts: str) -> None:
        try:
            # An `_id` counts once for each caller, so every process has the same name.
            async with (
                asyncio.timeout(TIMEOUT),
                Switchboard(self.url, worker="deepagents") as layer,
            ):
                await layer.run_statement(";\n".join(inserts))
        except Exception as error:
            logger.warning("couldn't record an agent's run: %r", error)


def _new_run(runtime: Runtime[Any]) -> Run | None:
    config = get_config()
    if config.get("configurable", {}).get("ls_agent_type") == "subagent":
        return None  # Its parent's middleware records it.
    info = runtime.execution_info
    return {
        "run_id": (info and info.run_id) or str(uuid4()),
        "agent": config.get("metadata", {}).get("lc_agent_name") or "agent",
        "parent_run_id": None,
    }


def _run(state: Any) -> Run | None:
    run: Run | None = state.get("_switchboard_run")
    return run


def _subagent(parent: Run, request: ToolCallRequest) -> Run | None:
    """The run that a call of deepagents' `task` tool starts. It's the same one when it resumes."""
    call = request.tool_call
    agent = call["args"].get("subagent_type")
    if call["name"] != "task" or not agent:
        return None
    parent_id = parent["run_id"]
    return {"run_id": f"{parent_id}/{call['id']}", "agent": agent, "parent_run_id": parent_id}


def _started(run: Run) -> str:
    return _insert("run_started", {"_id": f"{run['run_id']}/started", **run})


def _finished(run: Run, status: Literal["succeeded", "failed"]) -> str:
    return _insert("run_finished", {"_id": f"{run['run_id']}/{status}", **run, "status": status})


def _insert(event: str, row: dict[str, Any]) -> str:
    values = ("NULL" if value is None else _quoted(value) for value in row.values())
    return f"INSERT INTO agent.deepagents.{event} ({', '.join(row)}) VALUES ({', '.join(values)})"


def _quoted(value: str) -> str:
    return "'" + value.replace("'", "''") + "'"
