import os
import socket
import subprocess
import sys
import time
from collections.abc import Iterator
from pathlib import Path

import httpx
import pytest
from deployment import deployment

HERE = Path(__file__).parent
SERVER = HERE.parents[2] / "target/debug/serve"

live = bool(os.environ.get("SWITCHBOARD_LIVE"))


@pytest.fixture
def layer_url(request: pytest.FixtureRequest) -> Iterator[str]:
    """A Switchboard server on a fresh log. `cargo xtask sdks` builds it."""
    database = "swb_langgraph_" + request.node.name[:45].lower()
    with subprocess.Popen(
        [SERVER, database], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
    ) as server:
        assert server.stdin and server.stdout
        yield server.stdout.readline().strip()
        server.stdin.close()


@pytest.fixture
def failures() -> list[int]:
    """Statuses the deployment answers its next requests with. Not for a live one."""
    if live:
        pytest.skip("can't make a live deployment fail")
    return []


@pytest.fixture
def keys() -> list[str | None]:
    """The API key of each request to the deployment. Not for a live one."""
    return []


@pytest.fixture
def url(request: pytest.FixtureRequest, keys: list[str | None]) -> Iterator[str]:
    """The deployment that serves graph.py."""
    if live:
        yield request.getfixturevalue("dev_server")
        return
    failures = request.getfixturevalue("failures")
    with deployment(failures, keys) as url:
        yield url


@pytest.fixture(scope="session")
def dev_server() -> Iterator[str]:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    command = [Path(sys.executable).with_name("langgraph"), "dev", "--no-browser", "--no-reload"]
    with subprocess.Popen(
        [*command, "--port", str(port)],
        cwd=HERE,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    ) as server:
        url = f"http://127.0.0.1:{port}"
        for _ in range(120):
            try:
                httpx.get(f"{url}/ok").raise_for_status()
                break
            except httpx.HTTPError:
                time.sleep(0.5)
        yield url
        server.terminate()
