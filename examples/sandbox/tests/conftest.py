import subprocess
from collections.abc import AsyncIterator, Iterator
from contextlib import asynccontextmanager
from pathlib import Path

import httpx
import pytest

from bridge.events import app
from bridge.github import GitHub
from bridge.journal import Journal
from bridge.slack import Slack

from .stand_ins import FakeGitHub, FakeSlack, served

SERVER = Path(__file__).parents[3] / "target/debug/serve"


@pytest.fixture
def url(request: pytest.FixtureRequest) -> Iterator[str]:
    """A Switchboard server on a fresh log. `cargo xtask sdks` builds it."""
    database = "swb_sandbox_" + request.node.name[:45].lower()
    with subprocess.Popen(
        [SERVER, database], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as server:
        assert server.stdin and server.stdout
        yield server.stdout.readline().strip()
        server.stdin.close()


@pytest.fixture
async def github() -> AsyncIterator[FakeGitHub]:
    github = FakeGitHub()
    async with served(github.app()) as github.url:
        yield github


@asynccontextmanager
async def bridge(
    data: Path, github: FakeGitHub, slack: FakeSlack
) -> AsyncIterator[tuple[httpx.AsyncClient, Journal]]:
    """The two MCP servers: a client of them, and their journal."""
    journal = Journal(data / "bridge.db")
    async with (
        served(slack.app()) as slack_url,
        Slack(journal, "xapp-test", f"{slack_url}/") as messages,
        GitHub(journal, "token", github.url, 0.2) as pulls,
        served(app(journal, [messages, pulls], next_poll_ms=100)) as url,
        httpx.AsyncClient(base_url=url) as client,
    ):
        yield client, journal
    journal.close()
