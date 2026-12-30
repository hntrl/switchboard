"""Lets the agent through to Switchboard's /mcp and nowhere else, with a token.

Switchboard has no login, and the agent is on another machine. Put https in front of this.
"""

import os
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from secrets import compare_digest

import httpx
import uvicorn
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import Response
from starlette.routing import Route


def proxy(switchboard: str, token: str) -> Starlette:
    if not token:
        raise ValueError("the proxy needs a token")
    expected = f"Bearer {token}".encode()
    http = httpx.AsyncClient(base_url=switchboard, timeout=60)

    @asynccontextmanager
    async def lifespan(_: Starlette) -> AsyncIterator[None]:
        async with http:
            yield

    async def forward(request: Request) -> Response:
        if not compare_digest(request.headers.get("authorization", "").encode(), expected):
            return Response(status_code=401)
        headers = {
            name: value
            for name, value in request.headers.items()
            if name in ("accept", "content-type") or name.startswith("mcp-")
        }
        # It says who the agent is, whatever the request says.
        headers["switchboard-caller"] = "handler"
        try:
            answer = await http.post("/mcp", content=await request.body(), headers=headers)
        except httpx.HTTPError:
            return Response(status_code=502)
        return Response(
            answer.content, answer.status_code, media_type=answer.headers.get("content-type")
        )

    return Starlette(routes=[Route("/mcp", forward, methods=["POST"])], lifespan=lifespan)


if __name__ == "__main__":
    uvicorn.run(
        proxy(
            os.environ.get("SWITCHBOARD_LOCAL_URL", "http://127.0.0.1:7922"),
            os.environ["SWITCHBOARD_TOKEN"],
        ),
        port=int(os.environ.get("PROXY_PORT", "7940")),
    )
