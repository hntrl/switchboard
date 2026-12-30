import asyncio
import subprocess
import sys
from collections.abc import AsyncIterator, Iterator
from pathlib import Path

import pytest
from switchboard_sdk import Switchboard

from tools import github, switchboard

from .stand_ins import Deployment, GitHub, LangSmith, served

SERVER = Path(__file__).parents[3] / "target/debug/serve"


@pytest.fixture(autouse=True)
def connections(monkeypatch: pytest.MonkeyPatch) -> None:
    async def get(slug: str, _: object) -> str:
        return f"token of {slug}"

    for module in (switchboard, github):
        monkeypatch.setattr(module.connections, "get", get)
    monkeypatch.setattr(switchboard, "_guide", None)
    # The model is made, and never called.
    monkeypatch.setenv("ANTHROPIC_API_KEY", "key")


@pytest.fixture
def url(request: pytest.FixtureRequest, monkeypatch: pytest.MonkeyPatch) -> Iterator[str]:
    """A Switchboard server on a fresh log. `cargo xtask sdks` builds it."""
    database = "swb_blank_agent_" + request.node.name[:40].lower()
    with subprocess.Popen(
        [SERVER, database], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as server:
        assert server.stdin and server.stdout
        url = server.stdout.readline().strip()
        monkeypatch.setenv("SWITCHBOARD_URL", url)
        yield url
        server.stdin.close()


@pytest.fixture
async def layer(url: str) -> AsyncIterator[Switchboard]:
    async with Switchboard(url) as layer:
        yield layer


@pytest.fixture
async def deployment(url: str, layer: Switchboard) -> AsyncIterator[Deployment]:
    """A deployment of the agent, the target that starts it, and the real worker."""
    deployment = Deployment()
    async with served(deployment.app()) as deployment.url:
        worker = await asyncio.create_subprocess_exec(
            sys.executable, "-m", "switchboard_langgraph", "--url", url, "--target", "agent"
        )
        try:
            async with asyncio.timeout(20):
                while not await layer.select("SELECT name FROM system.target_types"):
                    await asyncio.sleep(0.05)
            await layer.run_statement(
                "CREATE TARGET agent TYPE langgraph"
                f" OPTIONS (deployment_url = '{deployment.url}', assistant = 'blank-agent')"
            )
            yield deployment
        finally:
            worker.kill()
            await worker.wait()
            await deployment.close()


@pytest.fixture
async def langsmith(monkeypatch: pytest.MonkeyPatch) -> AsyncIterator[LangSmith]:
    langsmith = LangSmith()
    async with served(langsmith.app()) as url:
        monkeypatch.setenv("LANGSMITH_ENDPOINT", url)
        monkeypatch.setenv("LANGSMITH_API_KEY", "key")
        yield langsmith


@pytest.fixture
async def hub(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> AsyncIterator[GitHub]:
    hub = GitHub(tmp_path / "acme-app.git")
    async with served(hub.app()) as url:
        monkeypatch.setattr(github, "GITHUB", url)
        monkeypatch.setattr(github, "API", f"{url}/api")
        yield hub
