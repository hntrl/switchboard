import os
import subprocess
from collections.abc import Iterator
from pathlib import Path

import pytest

ROOT = Path(__file__).parents[3]


@pytest.fixture
def url(request: pytest.FixtureRequest) -> Iterator[str]:
    """A server on a fresh log. `cargo xtask sdks` builds it."""
    database = "swb_py_" + request.node.name[:50].lower()
    serve = ROOT / "target/debug/serve"
    with subprocess.Popen(
        [serve, database], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=os.environ
    ) as server:
        assert server.stdin and server.stdout
        yield server.stdout.readline().strip()
        server.stdin.close()
