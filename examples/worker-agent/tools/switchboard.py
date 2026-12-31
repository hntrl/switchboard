"""Switchboard, over MCP."""

import asyncio
import os
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from dataclasses import dataclass
from functools import cache

from httpx2 import AsyncClient
from langchain.tools import ToolRuntime, tool
from langchain_core.tools import ToolException
from langsmith.sandbox import Sandboxes, ServiceURL
from managed_deepagents import connections
from mcp import Client
from mcp.client.streamable_http import streamable_http_client

TARGET = "agent"


@dataclass
class Context:
    """What a run is started with."""

    __switchboard_token__: str | None = None
    """The LangGraph worker's, for what a delivery started."""
    model: str | None = None
    """The model that answers, if it isn't the default."""


@tool
async def run_statement(sql: str, runtime: ToolRuntime[Context]) -> str:
    """Runs one or more Switchboard statements, separated by `;`, and gives a result for each."""
    # The worker sends its LangSmith key to its target's URL, so that isn't the model's to change.
    if "deployment_url" in sql.lower():
        raise ToolException(f"targets can't be created or moved from here: deliver to {TARGET}")
    # Runs that no delivery started have no token.
    token = runtime.context.__switchboard_token__ if runtime.context else None
    async with _connect(token) as switchboard:
        result = await switchboard.call_tool("run_statement", {"sql": sql})
    text = "\n".join(block.text for block in result.content if block.type == "text")
    if result.is_error:
        raise ToolException(text)
    return text


_guide: str | None = None


async def guide() -> str:
    """How to write its SQL, which the server says to everyone who connects."""
    global _guide
    if _guide is None:
        async with _connect() as switchboard:
            _guide = switchboard.instructions or ""
    return _guide


@asynccontextmanager
async def _connect(token: str | None = None) -> AsyncIterator[Client]:
    url, headers = await asyncio.to_thread(_address)
    credential = await connections.get("worker-agent-switchboard", {"type": "agent"})
    headers |= {"Authorization": f"Bearer {credential}", "Switchboard-Caller": TARGET}
    if token:
        headers["Switchboard-Token"] = token
    async with AsyncClient(headers=headers, timeout=60) as http:
        transport = streamable_http_client(f"{url.rstrip('/')}/mcp", http_client=http)
        async with Client(transport) as switchboard:
            yield switchboard


def _address() -> tuple[str, dict[str, str]]:
    """Where Switchboard is, and what lets a request in there."""
    if not os.environ.get("SWITCHBOARD_SANDBOX"):
        return os.environ["SWITCHBOARD_URL"], {}
    service = _service()
    # Both ask for a new token when the last one is about to run out.
    return service.service_url, {"X-Langsmith-Sandbox-Service-Token": service.token}


@cache
def _service() -> ServiceURL:
    port = int(os.environ.get("SWITCHBOARD_PORT") or 7940)
    return Sandboxes().service(os.environ["SWITCHBOARD_SANDBOX"], port=port)
