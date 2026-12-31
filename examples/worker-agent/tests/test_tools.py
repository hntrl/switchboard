import asyncio
import subprocess
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
from deepagents.backends import LocalShellBackend
from langchain_core.tools import ToolException

from tools import switchboard
from tools.github import open_pull_request

from .stand_ins import GitHub, LangSmith


async def test_it_renews_the_token_for_the_sandbox(
    langsmith: LangSmith, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("SWITCHBOARD_SANDBOX", "switchboard")
    monkeypatch.setenv("SWITCHBOARD_PORT", "7940")
    switchboard._service.cache_clear()
    header = "X-Langsmith-Sandbox-Service-Token"
    url, first = await asyncio.to_thread(switchboard._address)
    _, second = await asyncio.to_thread(switchboard._address)
    switchboard._service.cache_clear()
    assert url == "https://box--7940.example.com/"
    assert first[header] != second[header]


class Clone:
    """A clone of acme/app in the sandbox, with a branch of the agent's."""

    def __init__(self, directory: Path, hub: GitHub) -> None:
        self.directory = directory
        self.hub = hub
        self.git("init", "--quiet", "--bare", "--initial-branch=main", str(hub.repo))
        self.git("init", "--quiet", "--initial-branch=main")
        self.git("config", "user.name", "Agent")
        self.git("config", "user.email", "agent@example.com")
        self.git("config", "remote.origin.url", "https://github.com/acme/app.git")
        self.git("config", f"url.{hub.repo}.insteadOf", "https://github.com/acme/app.git")
        self.commit("first")
        self.git("push", "--quiet", "origin", "main")
        self.git("switch", "--quiet", "--create", "agent/fix-it")

    def git(self, *args: str) -> str:
        command = ["git", "-C", str(self.directory), *args]
        return subprocess.run(command, check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, text: str) -> None:
        (self.directory / "file").write_text(text * 1000)
        self.git("add", "file")
        self.git("commit", "--quiet", "--message", text)

    async def open(self, by: str | None = "langsmith:user:owner") -> str:
        principal = by and SimpleNamespace(id=by)
        runtime = SimpleNamespace(
            backend=LocalShellBackend("/", virtual_mode=False, inherit_env=True),
            server_info=SimpleNamespace(principal=principal),
        )
        opens: Any = open_pull_request
        answer: str = await opens.coroutine(
            path=str(self.directory), title="Fix it", body="It was broken.", runtime=runtime
        )
        return answer


@pytest.fixture
def clone(tmp_path: Path, hub: GitHub, monkeypatch: pytest.MonkeyPatch) -> Clone:
    monkeypatch.setenv("GITHUB_WRITES_FOR", "owner")
    monkeypatch.setenv("GITHUB_REPOS", "acme/App")
    (tmp_path / "clone").mkdir()
    return Clone(tmp_path / "clone", hub)


async def test_it_opens_a_draft_from_a_new_branch(clone: Clone) -> None:
    clone.commit("second")
    assert await clone.open() == "Opened https://github.com/acme/app/pull/1"
    [pull] = clone.hub.pulls
    assert pull["draft"] and pull["head"] == "agent/fix-it" and pull["base"] == "main"
    pushed = clone.git("ls-remote", "origin")
    assert clone.git("rev-parse", "HEAD") in pushed
    clone.commit("third")
    with pytest.raises(ToolException, match="name another branch"):
        await clone.open()
    assert clone.git("ls-remote", "origin") == pushed


async def test_it_writes_nothing_else_to_github(
    clone: Clone, monkeypatch: pytest.MonkeyPatch
) -> None:
    before = clone.git("ls-remote", "origin")
    clone.commit("second")
    for someone in (None, "langsmith:user:someone"):
        with pytest.raises(ToolException, match="API key"):
            await clone.open(by=someone)
    with monkeypatch.context() as patch:
        patch.setenv("GITHUB_REPOS", "acme/another")
        with pytest.raises(ToolException, match="isn't one of the repos"):
            await clone.open()
    clone.git("switch", "--quiet", "main")
    clone.git("merge", "--quiet", "agent/fix-it")
    with pytest.raises(ToolException, match="not main"):
        await clone.open()
    monkeypatch.delenv("GITHUB_WRITES_FOR")
    with pytest.raises(ToolException, match="read-only"):
        await clone.open()
    assert clone.git("ls-remote", "origin") == before and not clone.hub.pulls
