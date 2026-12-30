import asyncio
import json
import subprocess
from pathlib import Path
from types import SimpleNamespace
from typing import Any
from uuid import uuid4

import pytest
from deepagents.backends import LocalShellBackend
from langchain_core.tools import ToolException

from tools import switchboard
from tools.github import open_pull_request
from tools.traces import read_traces

from .stand_ins import GitHub, LangSmith


def run_of(project: str) -> dict[str, Any]:
    return {"id": str(uuid4()), "project_id": project, "name": "agent", "status": "success"}


async def test_it_reads_the_traces_of_its_own_project(
    langsmith: LangSmith, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("LANGSMITH_PROJECT", "blank-agent")
    langsmith.runs = [run_of(langsmith.project)]
    [run] = json.loads(await read_traces.ainvoke({}))
    assert run["name"] == "agent"
    [query] = langsmith.queries
    assert query["project_ids"] == [langsmith.project] and query["is_root"]


async def test_it_cant_read_another_projects_traces(
    langsmith: LangSmith, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setenv("LANGSMITH_PROJECT", "blank-agent")
    langsmith.runs = [run_of(langsmith.project), run_of(str(uuid4()))]
    with pytest.raises(ToolException, match="another project"):
        await read_traces.ainvoke({"run_id": langsmith.runs[1]["id"]})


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
    (tmp_path / "clone").mkdir()
    return Clone(tmp_path / "clone", hub)


async def test_it_opens_a_draft_and_pushes_more_to_it(clone: Clone) -> None:
    clone.commit("second")
    assert await clone.open() == "Opened https://github.com/acme/app/pull/1"
    [pull] = clone.hub.pulls
    assert pull["draft"] and pull["head"] == "agent/fix-it" and pull["base"] == "main"
    clone.commit("third")
    assert await clone.open() == "Pushed to https://github.com/acme/app/pull/1"
    pushed = clone.git("ls-remote", "origin", "agent/fix-it").split()[0]
    assert pushed == clone.git("rev-parse", "HEAD")


async def test_it_writes_nothing_else_to_github(
    clone: Clone, monkeypatch: pytest.MonkeyPatch
) -> None:
    before = clone.git("ls-remote", "origin")
    clone.commit("second")
    for someone in (None, "langsmith:user:someone"):
        with pytest.raises(ToolException, match="API key"):
            await clone.open(by=someone)
    clone.git("switch", "--quiet", "main")
    clone.git("merge", "--quiet", "agent/fix-it")
    with pytest.raises(ToolException, match="not main"):
        await clone.open()
    monkeypatch.delenv("GITHUB_WRITES_FOR")
    with pytest.raises(ToolException, match="read-only"):
        await clone.open()
    assert clone.git("ls-remote", "origin") == before and not clone.hub.pulls


async def test_it_doesnt_push_over_what_it_hasnt_seen(clone: Clone) -> None:
    clone.commit("second")
    await clone.open()
    clone.git("reset", "--quiet", "--hard", "main")
    clone.commit("another")
    with pytest.raises(ToolException, match="pull them first"):
        await clone.open()
