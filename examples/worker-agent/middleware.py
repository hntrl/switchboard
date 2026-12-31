"""What goes around the agent's model."""

import asyncio
from collections.abc import Awaitable, Callable
from typing import Any

from langchain.agents.middleware import (
    AgentMiddleware,
    AgentState,
    ModelRequest,
    ModelResponse,
    wrap_model_call,
)
from langchain.tools.tool_node import ToolCallRequest
from langchain_core.messages import ToolMessage
from langgraph.types import Command

from models import chat_model

ModelHandler = Callable[[ModelRequest[Any]], Awaitable[ModelResponse[Any]]]
ToolHandler = Callable[[ToolCallRequest], Awaitable[ToolMessage | Command[Any]]]

SUBAGENT_TOOLS = (
    "task",
    "start_async_task",
    "check_async_task",
    "update_async_task",
    "cancel_async_task",
    "list_async_tasks",
)


@wrap_model_call
async def chosen_model(request: ModelRequest[Any], handler: ModelHandler) -> ModelResponse[Any]:
    """Calls the model that the run's context names, if it names one."""
    context: Any = request.runtime.context
    if context and context.model:
        request = request.override(model=await asyncio.to_thread(chat_model, context.model))
    return await handler(request)


class NoSubagents(AgentMiddleware[AgentState[Any], Any, Any]):
    """Takes away the tools that start subagents: the limit doesn't count their model calls."""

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
        call = request.tool_call
        if call["name"] not in SUBAGENT_TOOLS:
            return await handler(request)
        return ToolMessage(
            "There are no subagents here.",
            name=call["name"],
            tool_call_id=call["id"],
            status="error",
        )
