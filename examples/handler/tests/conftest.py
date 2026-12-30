import asyncio
import os
import subprocess
from collections.abc import AsyncIterator, Iterator
from contextlib import asynccontextmanager
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from tempfile import TemporaryDirectory
from uuid import uuid4

import httpx
import pytest
from switchboard_langgraph import Worker
from switchboard_sdk import Switchboard, serve

from apply import apply
from bridge.events import app
from bridge.github import GitHub
from bridge.journal import Event, Journal
from bridge.slack import Slack

from .stand_ins import EXAMPLE, Deployment, FakeGitHub, FakeSlack, served

SERVER = EXAMPLE.parents[1] / "target/debug/switchboard-server"
CHANNEL = "C0HANDLER"


@pytest.fixture
def url() -> Iterator[str]:
    """A Switchboard server on a fresh log, the one that people run."""
    # Each has a Postgres of its own, too big for `tmp_path`, which keeps those of the last runs.
    with (
        TemporaryDirectory() as data,
        subprocess.Popen(
            [SERVER, "--data-dir", data, "--listen", "127.0.0.1:0"],
            stdout=subprocess.PIPE,
            text=True,
        ) as server,
    ):
        assert server.stdout
        address = next(line for line in server.stdout if line.startswith("listening"))
        yield address.removeprefix("listening on ").strip().removesuffix("/mcp")
        server.terminate()


@pytest.fixture
async def layer(url: str, monkeypatch: pytest.MonkeyPatch) -> AsyncIterator[Switchboard]:
    """The server, with the example's tasks. The agent and `task` find it by its settings."""
    monkeypatch.setenv("SWITCHBOARD_URL", url)
    monkeypatch.setenv("SWITCHBOARD_TOKEN", "token")
    monkeypatch.setenv("HANDLER_CHANNEL_ID", CHANNEL)
    async with Switchboard(url) as layer:
        await apply(layer, EXAMPLE / "sql/tasks.sql", {})
        yield layer


@pytest.fixture
async def deployment(monkeypatch: pytest.MonkeyPatch) -> AsyncIterator[Deployment]:
    deployment = Deployment()
    async with served(deployment.app()) as url:
        monkeypatch.setenv("DEPLOYMENT_URL", url)
        yield deployment
        await deployment.quiet()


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
) -> AsyncIterator[tuple[httpx.AsyncClient, Journal]]:
    """The bridge, on `port` if it's back after a stop: a client of it, and its journal."""
    journal = Journal(data / "bridge.db")
    sources = (
        Slack(journal, "xapp-test", f"{slack.url}/"),
        GitHub(journal, "token", github.url, 0.2),
    )
    async with (
        sources[0],
        sources[1],
        served(app(journal, sources, next_poll_ms=100), port) as url,
        httpx.AsyncClient(base_url=url) as client,
    ):
        yield client, journal
    journal.close()


async def attach(layer: Switchboard, bridge: httpx.AsyncClient) -> None:
    """Attaches the bridge, and waits until Switchboard listens to it."""
    settings = {"BRIDGE_URL": str(bridge.base_url).rstrip("/")}
    await apply(layer, EXAMPLE / "sql/attach.sql", settings)
    async with asyncio.timeout(20):
        while await layer.select("SELECT * FROM system.mcp_servers WHERE status <> 'listening'"):
            await asyncio.sleep(0.02)


@dataclass
class Outside:
    """What happens in Slack and on GitHub, from the bridge's journal on."""

    layer: Switchboard
    journal: Journal

    async def happens(self, server: str, name: str, **data: str | int) -> None:
        """Has the bridge see an event, and waits until Switchboard has it."""
        event = Event(uuid4().hex, name, datetime.now(UTC), data)
        self.journal.append(server, [event])
        query = f"SELECT _id FROM {server}.{name} WHERE _id = '{event.id}'"
        async with asyncio.timeout(20):
            while not await self.layer.select(query):
                await asyncio.sleep(0.02)

    async def says(self, text: str, **more: str) -> None:
        message = {"channel": CHANNEL, "thread_ts": "100.1", "ts": "100.2", "sender": "U0OWNER"}
        await self.happens("slack", "message.posted", **{**message, "text": text, **more})

    async def pull_request(self, event: str, number: int = 7, **more: str) -> None:
        await self.happens(
            "github", f"pull_request.{event}", repo="acme/app", number=number, **more
        )


@pytest.fixture
async def routes(
    layer: Switchboard,
    deployment: Deployment,
    tmp_path: Path,
    slack: FakeSlack,
    github: FakeGitHub,
) -> AsyncIterator[Outside]:
    """The bridge, the routes and the real worker."""
    async with bridge(tmp_path, slack, github) as (client, journal):
        await attach(layer, client)
        async with working(layer):
            yield Outside(layer, journal)


@asynccontextmanager
async def working(layer: Switchboard) -> AsyncIterator[None]:
    """Creates the routes, and delivers them while it's open."""
    settings = {"OWNER_SLACK_USER_ID": "U0OWNER", "OWNER_GITHUB_LOGIN": "owner", **os.environ}
    await apply(layer, EXAMPLE / "sql/routes.sql", settings)
    serving = asyncio.create_task(serve(layer, Worker().deliver, type="langgraph"))
    try:
        yield
    finally:
        serving.cancel()
        await asyncio.wait([serving])
