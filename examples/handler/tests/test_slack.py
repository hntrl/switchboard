from collections.abc import AsyncIterator
from typing import Any

import pytest
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route

from .conftest import CHANNEL
from .stand_ins import CommandFailed, command, served

THREAD = f"slack:{CHANNEL}:100.1"


@pytest.fixture
async def calls(monkeypatch: pytest.MonkeyPatch) -> AsyncIterator[list[tuple[str, Any]]]:
    """What the `slack` command asks of Slack's Web API."""
    calls: list[tuple[str, Any]] = []

    async def answer(request: Request) -> Response:
        body = await request.json()
        calls.append((request.path_params["method"], body))
        if body.get("name") == "unknown":
            return JSONResponse({"ok": False, "error": "invalid_name"})
        return JSONResponse({"ok": True, "channel": body["channel"], "ts": "300.1"})

    api = Starlette(routes=[Route("/{method}", answer, methods=["POST"])])
    async with served(api) as url:
        monkeypatch.setenv("SLACK_API_URL", url)
        monkeypatch.setenv("HANDLER_CHANNEL_ID", CHANNEL)
        yield calls


async def test_it_posts_replies_and_reacts(calls: list[tuple[str, Any]]) -> None:
    text = 'it\'s "up" \\ $HOME'
    assert await command("slack", "post", text) == f"slack:{CHANNEL}:300.1"
    await command("slack", "reply", THREAD, "done\nand dusted")
    await command("slack", "react", "slack:D0OWNER:100.2", ":eyes:")
    assert calls == [
        ("chat.postMessage", {"channel": CHANNEL, "text": text}),
        (
            "chat.postMessage",
            {"channel": CHANNEL, "thread_ts": "100.1", "text": "done\nand dusted"},
        ),
        ("reactions.add", {"channel": "D0OWNER", "timestamp": "100.2", "name": "eyes"}),
    ]


async def test_it_pings_people_and_nobody_else(calls: list[tuple[str, Any]]) -> None:
    text = "<!here> <!subteam^S01|@oncall> <!channel|everyone> <@U0OWNER>"
    await command("slack", "post", text)
    assert calls[0][1]["text"] == "@here @oncall @channel <@U0OWNER>"


async def test_it_writes_nowhere_else(calls: list[tuple[str, Any]]) -> None:
    with pytest.raises(CommandFailed, match="doesn't write in C0ELSEWHERE"):
        await command("slack", "reply", "slack:C0ELSEWHERE:1.1", "hi")
    # The conversation that asked tells the owner.
    with pytest.raises(CommandFailed, match="a task's thread doesn't write in Slack"):
        await command("slack", "reply", THREAD, "fixed", SWITCHBOARD_THREAD="task:fix")
    assert not calls
    with pytest.raises(CommandFailed, match="invalid_name"):
        await command("slack", "react", THREAD, "unknown")
