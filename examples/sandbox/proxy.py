"""The only way in from outside the sandbox: Switchboard has no login, so this asks for a token.

The agent's token gets it all of `/mcp`. The observer's gets it only what reads by design: MCP
Events, and live reads at `/live`, which take one `SELECT` and nothing else.
"""

import json
import os
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from secrets import compare_digest
from typing import Any

import httpx
import uvicorn
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, Response, StreamingResponse
from starlette.routing import Route

# What an MCP client says to connect and to watch events. Running a statement is `tools/call`.
READS = {
    "initialize",
    "notifications/cancelled",
    "notifications/initialized",
    "ping",
    "server/discover",
    "events/list",
    "events/poll",
    "events/stream",
}


def proxy(switchboard: str, agent: str, observer: str) -> Starlette:
    if not agent or not observer or agent == observer:
        raise ValueError("the agent and the observer each need a token of their own")
    http = httpx.AsyncClient(
        base_url=switchboard,
        # A stream can say nothing for as long as it likes.
        timeout=httpx.Timeout(60, read=None),
        headers={"accept-encoding": "identity"},
    )

    def caller(request: Request) -> str | None:
        given = request.headers.get("authorization", "").encode()
        for name, token in (("agent", agent), ("observer", observer)):
            if compare_digest(given, f"Bearer {token}".encode()):
                return name
        return None

    async def mcp(request: Request) -> Response:
        who, body = caller(request), await request.body()
        if who is None:
            return Response(status_code=401)
        if who == "observer":
            message = _json(body)
            if not isinstance(message, dict) or message.get("method") not in READS:
                return _refusal(message)
            # Exactly what was checked, however the original could be read.
            body = json.dumps(message).encode()
        headers = {
            name: value
            for name, value in request.headers.items()
            if name in ("accept", "content-type") or name.startswith("mcp-")
        }
        # The proxy says who it is, whatever the request says.
        headers["switchboard-caller"] = who
        if who == "agent" and (run := request.headers.get("switchboard-token")):
            headers["switchboard-token"] = run
        return await forward(http.build_request("POST", "/mcp", content=body, headers=headers))

    async def live(request: Request) -> Response:
        if caller(request) is None:
            return Response(status_code=401)
        return await forward(http.build_request("GET", f"/live?{request.url.query}"))

    async def forward(request: httpx.Request) -> Response:
        try:
            answer = await http.send(request, stream=True)
        except httpx.HTTPError:
            return Response(status_code=502)

        async def content() -> AsyncIterator[bytes]:
            try:
                async for chunk in answer.aiter_raw():
                    yield chunk
            finally:
                await answer.aclose()

        return StreamingResponse(
            content(), answer.status_code, media_type=answer.headers.get("content-type")
        )

    @asynccontextmanager
    async def lifespan(_: Starlette) -> AsyncIterator[None]:
        async with http:
            yield

    return Starlette(
        routes=[Route("/mcp", mcp, methods=["POST"]), Route("/live", live, methods=["GET"])],
        lifespan=lifespan,
    )


def _json(body: bytes) -> Any:
    try:
        return json.loads(body)
    except ValueError:
        return None


def _refusal(message: Any) -> Response:
    id = message.get("id") if isinstance(message, dict) else None
    error = {"code": -32_601, "message": "the observer's token only reads events"}
    return JSONResponse({"jsonrpc": "2.0", "id": id, "error": error}, 403)


if __name__ == "__main__":
    uvicorn.run(
        proxy(
            "http://127.0.0.1:7922",
            os.environ["SWITCHBOARD_AGENT_TOKEN"],
            os.environ["SWITCHBOARD_OBSERVER_TOKEN"],
        ),
        port=7940,
    )
