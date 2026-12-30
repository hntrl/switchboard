import asyncio
import os
import subprocess
from collections.abc import AsyncIterator, Iterator
from contextlib import asynccontextmanager

import pytest
from switchboard_langgraph import Worker
from switchboard_sdk import Switchboard, serve

from apply import apply

from .stand_ins import EXAMPLE, Deployment, served

SERVER = EXAMPLE.parents[1] / "target/debug/serve"
CHANNEL = "C0HANDLER"


@pytest.fixture
def url(request: pytest.FixtureRequest) -> Iterator[str]:
    """A Switchboard server on a fresh log. `cargo xtask sdks` builds it."""
    database = "swb_handler_" + request.node.name[:45].lower()
    with subprocess.Popen(
        [SERVER, database], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as server:
        assert server.stdin and server.stdout
        yield server.stdout.readline().strip()
        server.stdin.close()


@pytest.fixture
async def layer(url: str, monkeypatch: pytest.MonkeyPatch) -> AsyncIterator[Switchboard]:
    """The server, with the example's tasks. The agent and the commands find it by its settings."""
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
async def routes(layer: Switchboard, deployment: Deployment) -> AsyncIterator[None]:
    """The routes and the real worker, on events that a test inserts itself."""
    await apply(layer, EXAMPLE / "tests/github-and-slack.sql", {})
    async with working(layer):
        yield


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
