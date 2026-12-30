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
from slack_sdk.web.async_client import AsyncWebClient
from switchboard_sdk import Switchboard, serve

from apply import apply
from bridge.events import app
from bridge.github import GitHub
from bridge.journal import Event, Journal
from tools import slack as slack_tools
from worker import Worker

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
async def deployment(
    slack: FakeSlack, monkeypatch: pytest.MonkeyPatch
) -> AsyncIterator[Deployment]:
    deployment = Deployment()
    async with served(deployment.app()) as url:
        monkeypatch.setenv("DEPLOYMENT_URL", url)
        monkeypatch.setenv("SWITCHBOARD_CHANNEL_SECRET", "secret")
        # Where the channel starts runs: its own deployment.
        monkeypatch.setenv("MDA_CHANNEL_API_URL", url)
        monkeypatch.setenv("LANGSMITH_API_KEY", "key")
        monkeypatch.setenv("MDA_ASSISTANT_ID", "handler")
        yield deployment
        await deployment.quiet()


@pytest.fixture
async def slack(monkeypatch: pytest.MonkeyPatch) -> AsyncIterator[FakeSlack]:
    slack = FakeSlack()
    async with served(slack.app()) as url:

        async def client() -> AsyncWebClient:
            return AsyncWebClient("token", base_url=f"{url}/")

        monkeypatch.setattr(slack_tools, "slack", client)
        monkeypatch.setenv("HANDLER_CHANNEL_ID", CHANNEL)
        yield slack


@pytest.fixture
async def github() -> AsyncIterator[FakeGitHub]:
    github = FakeGitHub()
    async with served(github.app()) as github.url:
        yield github


@asynccontextmanager
async def bridge(
    data: Path, github: FakeGitHub, port: int = 0
) -> AsyncIterator[tuple[httpx.AsyncClient, Journal]]:
    """The bridge, on `port` if it's back after a stop: a client of it, and its journal."""
    journal = Journal(data / "bridge.db")
    async with (
        GitHub(journal, "token", github.url, 0.2) as source,
        served(app(journal, [source], next_poll_ms=100), port) as url,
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
    """What happens on GitHub, from the bridge's journal on."""

    layer: Switchboard
    journal: Journal

    async def pull_request(self, name: str, number: int = 7, **more: str) -> None:
        """Has the bridge see an event, and waits until Switchboard has it."""
        data = {"repo": "acme/app", "number": number, **more}
        event = Event(uuid4().hex, f"pull_request.{name}", datetime.now(UTC), data)
        self.journal.append("github", [event])
        query = f"SELECT _id FROM github.{event.name} WHERE _id = '{event.id}'"
        async with asyncio.timeout(20):
            while not await self.layer.select(query):
                await asyncio.sleep(0.02)


@pytest.fixture
async def routes(
    layer: Switchboard,
    deployment: Deployment,
    tmp_path: Path,
    github: FakeGitHub,
) -> AsyncIterator[Outside]:
    """The bridge, the routes and the real worker."""
    async with bridge(tmp_path, github) as (client, journal):
        await attach(layer, client)
        async with working(layer):
            yield Outside(layer, journal)


@asynccontextmanager
async def working(layer: Switchboard) -> AsyncIterator[None]:
    """Creates the routes, and delivers them while it's open."""
    settings = {"OWNER_GITHUB_LOGIN": "owner", **os.environ}
    await apply(layer, EXAMPLE / "sql/routes.sql", settings)
    async with httpx.AsyncClient() as http:
        worker = Worker(http, os.environ["SWITCHBOARD_CHANNEL_SECRET"], pause=0.05)
        serving = asyncio.create_task(serve(layer, worker.deliver, type="mda"))
        try:
            yield
        finally:
            serving.cancel()
            await asyncio.wait([serving])
