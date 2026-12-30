import asyncio
import subprocess
from collections.abc import AsyncIterator, Iterator
from contextlib import AsyncExitStack, asynccontextmanager
from pathlib import Path
from typing import Any

import httpx
import pytest
from switchboard_sdk import Switchboard

from apply import apply
from bridge.events import app
from bridge.github import GitHub
from bridge.journal import Journal
from bridge.slack import Slack

from .conftest import SERVER, working
from .stand_ins import EXAMPLE, Deployment, FakeGitHub, FakeSlack, command, served, until
from .test_github import SOMEONE, ago


@pytest.fixture
def url(tmp_path: Path) -> Iterator[str]:
    """The server that people run. The one the other tests use doesn't listen to MCP servers."""
    with subprocess.Popen(
        [
            SERVER.with_name("switchboard-server"),
            *("--data-dir", tmp_path / "log"),
            *("--listen", "127.0.0.1:0"),
        ],
        stdout=subprocess.PIPE,
        text=True,
    ) as server:
        assert server.stdout
        address = next(line for line in server.stdout if line.startswith("listening"))
        yield address.removeprefix("listening on ").strip().removesuffix("/mcp")
        server.terminate()


@pytest.fixture
async def slack() -> AsyncIterator[FakeSlack]:
    slack = FakeSlack()
    async with served(slack.app()) as slack.url:
        yield slack


@pytest.fixture
async def github() -> AsyncIterator[FakeGitHub]:
    github = FakeGitHub()
    async with served(github.app()) as github.url:
        yield github


@asynccontextmanager
async def bridge(
    data: Path, slack: FakeSlack, github: FakeGitHub, port: int = 0
) -> AsyncIterator[httpx.AsyncClient]:
    """The bridge, on `port` if it's back after a stop, and a client of it."""
    journal = Journal(data / "bridge.db")
    sources = (
        Slack(journal, "xapp-test", f"{slack.url}/"),
        GitHub(journal, "token", github.url, 0.2),
    )
    async with (
        sources[0],
        sources[1],
        served(app(journal, sources), port) as url,
        httpx.AsyncClient(base_url=url) as client,
    ):
        yield client
    journal.close()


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
    async with bridge(tmp_path, slack, github) as client:
        [listed] = (await call(client, "events/list"))["result"]["events"]
        assert listed["name"] == "message.posted"
        assert (await call(client, "events/poll", name="nothing"))["error"]["code"] == -32_023
        # A web page can't read it.
        page = {"origin": "https://example.com"}
        assert (await client.post("/slack", json={}, headers=page)).status_code == 403


async def test_messages_come_in_once_and_in_pages(
    tmp_path: Path, slack: FakeSlack, github: FakeGitHub
) -> None:
    async with bridge(tmp_path, slack, github) as client:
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
    async with bridge(tmp_path, slack, github) as client:
        cursor = (await poll(client, None))["cursor"]
        [old] = slack.sockets
        await old.send_json({"type": "disconnect", "reason": "refresh_requested"})
        await until("a new connection", lambda: slack.sockets[-1] is not old)
        await slack.send("2.1", "after")
        assert texts(await poll(client, cursor)) == ["after"]


async def test_a_cursor_outlives_a_restart(
    tmp_path: Path, slack: FakeSlack, github: FakeGitHub
) -> None:
    async with bridge(tmp_path, slack, github) as client:
        cursor = (await poll(client, None))["cursor"]
        await slack.send("3.1", "before the restart")
    async with bridge(tmp_path, slack, github) as client:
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
    async def listening() -> None:
        while True:
            servers = await layer.select("SELECT status FROM system.mcp_servers")
            if all(server["status"] == "listening" for server in servers):
                return
            await asyncio.sleep(0.05)

    async with AsyncExitStack() as stack:
        async with bridge(tmp_path, slack, github) as client:
            port = client.base_url.port or 0
            settings = {"BRIDGE_URL": f"http://127.0.0.1:{port}"}
            await apply(layer, EXAMPLE / "sql/attach.sql", settings)
            await asyncio.wait_for(listening(), 20)
            await stack.enter_async_context(working(layer))

            await slack.send("10.1", "watch my pull request")
            asked = (await deployment.run("watch my pull request")).switchboard
            assert asked["event"] == "slack:C0HANDLER:10.1"

            await command("task", "new", "Land it", "--id", "land", "--thread", asked["thread"])
            watch = ("watch", "land", "acme/app#7", "--on", "checks_completed", "--why", "land it")
            await command("task", *watch, SWITCHBOARD_THREAD="task:land")
            check = {"name": "test", "status": "completed", "conclusion": "failure"}
            github.checks = [check | {"completed_at": ago()}]
            checks = await deployment.run('"failed": "test (failure)"')
            assert checks.switchboard["thread"] == "task:land"
        requested = {"event": "review_requested", "id": 1, "actor": SOMEONE, "created_at": ago()}
        github.timeline.append(requested | {"requested_reviewer": {"login": "owner"}})
        async with bridge(tmp_path, slack, github, port):
            review = await deployment.run("asked to review acme/app#7")
            assert review.switchboard["thread"] == "github:acme/app#7"
