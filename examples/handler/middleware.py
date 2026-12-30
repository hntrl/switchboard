"""What the agent does around its model: who may start it, who hears from it, and its commands."""

import logging
import os
import shlex
from collections.abc import Awaitable, Callable
from pathlib import Path
from typing import Any, cast

from deepagents.backends.protocol import SandboxBackendProtocol
from fastmcp import Client
from langchain.agents.middleware import (
    AgentMiddleware,
    AgentState,
    ModelRequest,
    ModelResponse,
    before_agent,
)
from langchain.tools.tool_node import ToolCallRequest
from langchain_core.messages import AIMessage, AnyMessage, HumanMessage, ToolMessage
from langchain_core.tools import ToolException
from langgraph.errors import GraphBubbleUp
from langgraph.runtime import Runtime
from langgraph.types import Command

from state import HandlerState, Run
from tools.slack import ANSWERS, SLACK_TOOLS, post, slack_post_message, surface

logger = logging.getLogger(__name__)

SCRIPTS = Path(__file__).parent / "skills/board/scripts"
COMMANDS = ("task", "watch")
SUBAGENT_TOOLS = (
    "task",
    "start_async_task",
    "check_async_task",
    "update_async_task",
    "cancel_async_task",
    "list_async_tasks",
)

ModelHandler = Callable[[ModelRequest[Any]], Awaitable[ModelResponse[Any]]]
ToolHandler = Callable[[ToolCallRequest], Awaitable[ToolMessage | Command[Any]]]


@before_agent
def owner_only(state: AgentState[Any], runtime: Runtime[Any]) -> None:
    """Refuses runs that weren't started with the owner's API key.

    Everyone in the LangSmith workspace can call the deployment, and every run has the owner's
    GitHub token.
    """
    principal = getattr(runtime.server_info, "principal", None)
    if not principal or principal.id != f"langsmith:user:{os.environ['OWNER_LANGSMITH_USER_ID']}":
        # It fails the run, so what comes after it doesn't reply either.
        raise PermissionError("only the owner's API key can start a run")


class Reply(AgentMiddleware[HandlerState, Any, Any]):
    """Replies to whoever asked, with the run's final message or the error that ended it."""

    state_schema = HandlerState

    async def awrap_model_call(
        self, request: ModelRequest[Any], handler: ModelHandler
    ) -> ModelResponse[Any]:
        try:
            return await handler(request)
        except GraphBubbleUp:
            raise
        except Exception as error:
            why = f"The run failed, and won't go on by itself. {error!r}"[:1000]
            try:
                await _reply(request.state, request.runtime, "failure", why)
            except Exception:
                # The message it was to answer stays without one, which a query can find.
                logger.exception("couldn't report a failed run")
            raise

    async def aafter_agent(self, state: HandlerState, runtime: Runtime[Any]) -> None:
        last = state["messages"][-1]
        text = last.text.strip() if isinstance(last, AIMessage) else ""
        await _reply(state, runtime, "reply", text or "The run ended without a final message.")


async def _reply(state: Any, runtime: Runtime[Any], kind: str, body: str) -> None:
    """Sends `body` to the thread that the run's `reply_to` names, if it has one.

    The message has no `reply_to` of its own, so nothing answers it. Its id comes from the run's, so
    a run that's tried again doesn't say it twice.
    """
    run: Run | None = state.get("switchboard")
    if not run or not run["reply_to"]:
        return
    run_id = _run_id(runtime)
    if not run_id:
        raise RuntimeError("the run has no id, so its reply can't have one")
    values = (f"{kind}-{run_id}", run["reply_to"], f"From {run['thread']}:\n\n{body}")
    sql = (
        f"INSERT INTO thread.message IN RESPONSE TO ({_quoted(run['event'])})"
        f" (_id, to_thread, body) VALUES ({', '.join(map(_quoted, values))})"
    )
    url = os.environ["SWITCHBOARD_URL"].rstrip("/") + "/mcp"
    async with Client(url, auth=os.environ["SWITCHBOARD_TOKEN"], timeout=30) as switchboard:
        await switchboard.call_tool("run_statement", {"sql": sql})


NUDGES = 2
NUDGE = """Nobody has seen that: in this conversation only your Slack tools reach the owner. If you
have something to tell them, call reply_in_slack now. If their message only needs acknowledging,
call react_in_slack. If a task's update isn't worth their time, call no_reply_needed."""


class Conversation(AgentMiddleware[HandlerState, Any, Any]):
    """Offers the Slack tools where they work, and has every run in a conversation use one.

    A run that would end without one is asked again. If that doesn't help, its text is posted: it's
    better said twice than lost.
    """

    state_schema = HandlerState

    async def awrap_model_call(
        self, request: ModelRequest[Any], handler: ModelHandler
    ) -> ModelResponse[Any]:
        run = cast(HandlerState, request.state).get("switchboard")
        where = surface(run)
        offered = {"conversation": ANSWERS, "elsewhere": [slack_post_message]}.get(where or "", [])
        hidden = {tool.name for tool in SLACK_TOOLS if tool not in offered}
        request = request.override(
            tools=[tool for tool in request.tools if getattr(tool, "name", None) not in hidden]
        )
        response = await handler(request)
        if not run or where != "conversation" or _answered(request.state["messages"]):
            return response

        said = ""
        for left in reversed(range(NUDGES + 1)):
            last = response.result[-1]
            if not isinstance(last, AIMessage) or last.tool_calls:
                return response
            said = last.text.strip() or said
            if left:
                # An API can refuse an empty message.
                unseen = [last] if last.content else []
                messages = [*request.messages, *unseen, HumanMessage(NUDGE)]
                response = await handler(request.override(messages=messages))
        logger.warning("%s: it never used its Slack tools", run["thread"])
        if said:
            try:
                await post(said, run["thread"])
            except ToolException:
                logger.exception("couldn't post what it said")
        return response


def _answered(messages: list[AnyMessage]) -> bool:
    """Whether one of the Slack tools has worked since the message that started the run."""
    names = [tool.name for tool in ANSWERS]
    for message in reversed(messages):
        if isinstance(message, HumanMessage):
            return False
        if isinstance(message, ToolMessage) and message.name in names and message.status != "error":
            return True
    return False


class NoSubagents(AgentMiddleware[AgentState[Any], Any, Any]):
    """Takes away the tools that start subagents.

    Here `task` is a shell command, and other threads do what subagents would.
    """

    async def awrap_model_call(
        self, request: ModelRequest[Any], handler: ModelHandler
    ) -> ModelResponse[Any]:
        tools = [
            tool for tool in request.tools if getattr(tool, "name", None) not in SUBAGENT_TOOLS
        ]
        return await handler(request.override(tools=tools))

    async def awrap_tool_call(
        self, request: ToolCallRequest, handler: ToolHandler
    ) -> ToolMessage | Command[Any]:
        if request.tool_call["name"] not in SUBAGENT_TOOLS:
            return await handler(request)
        return _refused(
            request,
            "There are no subagents here. `task` is a shell command: run it with `execute`.",
        )


class Commands(AgentMiddleware[HandlerState, Any, Any]):
    """Has the board skill's commands in the sandbox before a run's first shell command.

    The shell can't see /skills/, so they're put on its PATH, with the settings and what the run was
    told. Each run does it again, so a deploy reaches old threads.
    """

    state_schema = HandlerState

    def __init__(self, home: str = "/usr/local/lib/handler", bin: str = "/usr/local/bin") -> None:
        super().__init__()
        self.home = home
        self.bin = bin
        self._installed: dict[str, str | None] = {}
        """The run that each thread last had them installed for."""

    async def awrap_tool_call(
        self, request: ToolCallRequest, handler: ToolHandler
    ) -> ToolMessage | Command[Any]:
        # Managed Deep Agents adds the sandbox to the runtime.
        sandbox: SandboxBackendProtocol | None = getattr(request.runtime, "backend", None)
        if request.tool_call["name"] != "execute" or not sandbox:
            return await handler(request)
        run: Run | None = request.state.get("switchboard")
        thread, run_id = run["thread"] if run else "", _run_id(request.runtime)
        if not run_id or self._installed.get(thread) != run_id:
            try:
                await self._install(sandbox, run)
            except Exception as error:
                return _refused(request, f"`task` and `watch` couldn't be installed: {error!r}")
            self._installed[thread] = run_id
        return await handler(request)

    async def _install(self, sandbox: SandboxBackendProtocol, run: Run | None) -> None:
        # They read these from a file, so the agent can't pass for another thread by mistake.
        env = {
            "SWITCHBOARD_URL": os.environ["SWITCHBOARD_URL"],
            "SWITCHBOARD_THREAD": run["thread"] if run else "",
            "SWITCHBOARD_EVENT": run["event"] if run else "",
            "SWITCHBOARD_REPLY_TO": (run["reply_to"] if run else None) or "",
        }
        settings = "".join(f"{name}={shlex.quote(value)}\n" for name, value in env.items())
        files = {name: (SCRIPTS / name).read_bytes() for name in ("common", *COMMANDS)}
        files["env"] = settings.encode()
        await _shell(sandbox, f"mkdir -p {self.home} {self.bin}")
        uploads = [(f"{self.home}/{name}", content) for name, content in files.items()]
        for uploaded in await sandbox.aupload_files(uploads):
            if uploaded.error:
                raise RuntimeError(f"{uploaded.path}: {uploaded.error}")
        paths = " ".join(f"{self.home}/{name}" for name in COMMANDS)
        await _shell(sandbox, f"chmod +x {paths} && ln -sf {paths} {self.bin}/")


async def _shell(sandbox: SandboxBackendProtocol, command: str) -> None:
    done = await sandbox.aexecute(command)
    if done.exit_code != 0:
        raise RuntimeError(done.output)


def _refused(request: ToolCallRequest, why: str) -> ToolMessage:
    call = request.tool_call
    return ToolMessage(why, name=call["name"], tool_call_id=call["id"], status="error")


def _run_id(runtime: Any) -> str | None:
    """The deployment's id for the run, which stays the same when it's tried again."""
    info = runtime.execution_info
    return info.run_id if info else None


def _quoted(value: str) -> str:
    return "'" + value.replace("'", "''") + "'"
