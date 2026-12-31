"""The only way in from outside the sandbox: Switchboard has no login, so this asks for a token.

The agent and an operator both get all of `/mcp` and `/live`. Each has its own token, so that the
log says which of them wrote something, and one can be replaced alone.
"""

import os
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from secrets import compare_digest

import httpx
import uvicorn
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import Response, StreamingResponse
from starlette.routing import Route


def proxy(switchboard: str, agent: str, operator: str) -> Starlette:
    if not agent or not operator or agent == operator:
        raise ValueError("the agent and the operator each need a token of their own")
    http = httpx.AsyncClient(
        base_url=switchboard,
        # A stream can say nothing for as long as it likes.
        timeout=httpx.Timeout(60, read=None),
        headers={"accept-encoding": "identity"},
    )

    def caller(request: Request) -> str | None:
        given = request.headers.get("authorization", "").encode()
        for name, token in (("agent", agent), ("operator", operator)):
            if compare_digest(given, f"Bearer {token}".encode()):
                return name
        return None

    async def mcp(request: Request) -> Response:
        if (who := caller(request)) is None:
            return Response(status_code=401)
        headers = {
            name: value
            for name, value in request.headers.items()
            if name in ("accept", "content-type") or name.startswith("mcp-")
        }
        # The proxy says who it is, whatever the request says.
        headers["switchboard-caller"] = who
        if run := request.headers.get("switchboard-token"):
            headers["switchboard-token"] = run
        return await forward(
            http.build_request("POST", "/mcp", content=await request.body(), headers=headers)
        )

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


if __name__ == "__main__":
    uvicorn.run(
        proxy(
            "http://127.0.0.1:7922",
            os.environ["SWITCHBOARD_AGENT_TOKEN"],
            os.environ["SWITCHBOARD_OPERATOR_TOKEN"],
        ),
        port=7940,
    )
