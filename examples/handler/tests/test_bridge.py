from contextlib import AsyncExitStack
from pathlib import Path
from typing import Any

import httpx
from switchboard_sdk import Switchboard

from .conftest import attach, bridge, working
from .stand_ins import Deployment, FakeGitHub, FakeSlack, command, until
from .test_github import SOMEONE, ago


async def call(client: httpx.AsyncClient, method: str, headers: Any = None, **params: Any) -> Any:
    """A JSON-RPC call to the Slack server, as Switchboard makes them."""
    answer = await client.post(
        "/slack",
        json={"jsonrpc": "2.0", "id": 1, "method": method, "params": params},
        headers={"accept": "application/json, text/event-stream", **(headers or {})},
    )
    return answer.json()


async def poll(client: httpx.AsyncClient, cursor: str | None) -> Any:
    answer = await call(client, "events/poll", name="message.posted", cursor=cursor, maxEvents=2)
    return answer["result"]


def texts(page: Any) -> list[str]:
    return [event["data"]["text"] for event in page["events"]]


async def test_it_says_what_it_cant_do(
    tmp_path: Path, slack: FakeSlack, github: FakeGitHub
) -> None:
    async with bridge(tmp_path, slack, github) as (client, _):
        [listed] = (await call(client, "events/list"))["result"]["events"]
        assert listed["name"] == "message.posted"
        assert (await call(client, "events/poll", name="nothing"))["error"]["code"] == -32_023
        # A web page can't read it.
        page = {"origin": "https://example.com"}
        assert (await client.post("/slack", json={}, headers=page)).status_code == 403


async def test_messages_come_in_once_and_in_pages(
    tmp_path: Path, slack: FakeSlack, github: FakeGitHub
) -> None:
    async with bridge(tmp_path, slack, github) as (client, _):
        start = (await poll(client, None))["cursor"]
        await slack.send("1.1", "one")
        await slack.send("1.1", "one", "again")
        await slack.send("1.2", "an edit", subtype="message_changed")
        await slack.send("1.3", "its own", user="U0HANDLER")
        await slack.send("1.4", "two", thread_ts="1.1")
        forwarded = {"author_name": "Ann", "from_url": "https://x.slack.com/1", "text": "hello"}
        file = {"name": "a.png", "permalink": "https://x.slack.com/f"}
        await slack.send("1.5", "three", attachments=[forwarded], files=[file])
        first = await poll(client, start)
        second = await poll(client, first["cursor"])
    assert (texts(first), first["hasMore"]) == (["one", "two"], True)
    assert (texts(second), second["hasMore"]) == (["three"], False)
    assert [event["data"]["thread_ts"] for event in first["events"]] == ["1.1", "1.1"]
    assert second["events"][0]["data"]["quoted"] == (
        "Ann\nhttps://x.slack.com/1\nhello\n\nFile a.png: https://x.slack.com/f"
    )


async def test_a_new_connection_takes_over(
    tmp_path: Path, slack: FakeSlack, github: FakeGitHub
) -> None:
    async with bridge(tmp_path, slack, github) as (client, _):
        cursor = (await poll(client, None))["cursor"]
        [old] = slack.sockets
        await old.send_json({"type": "disconnect", "reason": "refresh_requested"})
        await until("a new connection", lambda: slack.sockets[-1] is not old)
        await slack.send("2.1", "after")
        assert texts(await poll(client, cursor)) == ["after"]


async def test_a_cursor_outlives_a_restart(
    tmp_path: Path, slack: FakeSlack, github: FakeGitHub
) -> None:
    async with bridge(tmp_path, slack, github) as (client, _):
        cursor = (await poll(client, None))["cursor"]
        await slack.send("3.1", "before the restart")
    async with bridge(tmp_path, slack, github) as (client, _):
        page = await poll(client, cursor)
        assert (texts(page), page["truncated"]) == (["before the restart"], False)
        assert (await poll(client, "lost.9"))["truncated"]


async def test_nothing_is_lost_while_its_down(
    tmp_path: Path,
    slack: FakeSlack,
    github: FakeGitHub,
    layer: Switchboard,
    deployment: Deployment,
) -> None:
    async with AsyncExitStack() as stack:
        async with bridge(tmp_path, slack, github) as (client, _):
            port = client.base_url.port or 0
            await attach(layer, client)
            await stack.enter_async_context(working(layer))

            await slack.send("10.1", "watch my pull request")
            asked = (await deployment.run("watch my pull request")).switchboard
            assert asked["event"] == "slack:C0HANDLER:10.1"

            await command("task", "new", "Land it", "--id", "land", "--thread", asked["thread"])
            watch = ("pr", "acme/app#7", "--on", "checks_completed", "--why", "land it")
            await command("watch", *watch, SWITCHBOARD_THREAD="task:land")
            check = {"name": "test", "status": "completed", "conclusion": "failure"}
            github.checks = [check | {"completed_at": ago()}]
            checks = await deployment.run('"failed": "test (failure)"')
            assert checks.switchboard["thread"] == "task:land"
        requested = {"event": "review_requested", "id": 1, "actor": SOMEONE, "created_at": ago()}
        github.timeline.append(requested | {"requested_reviewer": {"login": "owner"}})
        async with bridge(tmp_path, slack, github, port):
            review = await deployment.run("asked to review acme/app#7")
            assert review.switchboard["thread"] == "github:acme/app#7"
