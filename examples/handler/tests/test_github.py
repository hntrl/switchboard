from collections.abc import AsyncIterator
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

import httpx
import pytest

from bridge.github import GitHub
from bridge.journal import Event, Journal

from .stand_ins import PAGE, FakeGitHub, served

SOMEONE = {"login": "someone"}


def ago(**how_long: float) -> str:
    return (datetime.now(UTC) - timedelta(**how_long)).isoformat()


def comment(id: int, body: str = "hi", at: str = "") -> dict[str, Any]:
    at = at or ago()
    return {"event": "commented", "id": id, "actor": SOMEONE, "created_at": at, "body": body}


@dataclass
class Bridge:
    """The bridge's GitHub, on one that has a comment from before it started."""

    api: FakeGitHub
    url: str
    journal: Journal
    start: str = ""

    def github(self) -> GitHub:
        return GitHub(self.journal, "token", self.url)

    def seen(self, name: str) -> list[Event]:
        page = self.journal.read("github", f"pull_request.{name}", self.start, 1000)
        return [event for _, event in page.events]


@pytest.fixture
async def bridge(tmp_path: Path) -> AsyncIterator[Bridge]:
    api = FakeGitHub(timeline=[comment(1, "before it started", ago(hours=1))])
    async with served(api.app()) as url:
        bridge = Bridge(api, url, Journal(tmp_path / "bridge.db"))
        bridge.start = bridge.journal.read("github", "", None, 1).cursor
        await bridge.github().look()
        yield bridge
        bridge.journal.close()


async def test_each_thing_is_one_event(bridge: Bridge) -> None:
    asked = {"event": "review_requested", "actor": SOMEONE, "created_at": ago()}
    bridge.api.timeline += [
        {"event": "committed", "sha": "abc"},
        comment(2, "x" * 5000),
        {**asked, "id": 3, "requested_reviewer": {"login": "owner"}},
        {**asked, "id": 4, "requested_team": {"slug": "core"}},
        {
            "event": "reviewed",
            "id": 5,
            "user": SOMEONE,
            "submitted_at": ago(),
            "state": "approved",
            "body": None,
        },
        {"event": "labeled", "id": 6, "actor": SOMEONE, "created_at": ago()},
    ]
    github = bridge.github()
    await github.look()
    await github.look()
    [commented] = bridge.seen("commented")
    assert commented.id == "github:commented:2"
    assert commented.data["body"] == "x" * 4000 + "… (cut short)"
    reviewers = [event.data["reviewer"] for event in bridge.seen("review_requested")]
    assert reviewers == ["owner", "acme/core"]
    [reviewed] = bridge.seen("reviewed")
    assert reviewed.data == {
        "repo": "acme/app",
        "number": 7,
        "title": "Fix it",
        "url": "https://github.com/acme/app/pull/7",
        "author": "owner",
        "sender": "someone",
        "state": "approved",
        "body": "",
    }
    assert bridge.api.not_modified > 0


async def test_merging_isnt_closing(bridge: Bridge) -> None:
    at = ago()
    for id, name in enumerate(("merged", "closed"), start=2):
        bridge.api.timeline.append({"event": name, "id": id, "actor": SOMEONE, "created_at": at})
    bridge.api.merged_at = at
    await bridge.github().look()
    assert len(bridge.seen("merged")) == 1
    assert not bridge.seen("closed")


async def test_a_long_timeline_is_read_from_its_end(bridge: Bridge) -> None:
    github = bridge.github()
    old = ago(hours=1)
    bridge.api.timeline = [comment(id, "old", old) for id in range(10, 10 + PAGE)]
    await github.look()
    bridge.api.timeline += [comment(id) for id in range(1000, 1050 + PAGE)]
    await github.look()
    assert len(bridge.seen("commented")) == PAGE + 50


async def test_checks_count_once_theyve_all_finished(bridge: Bridge) -> None:
    def check(name: str, conclusion: str | None, at: str = "") -> dict[str, Any]:
        done = {"status": "completed", "completed_at": at or ago()}
        unfinished = {"status": "in_progress", "completed_at": None}
        return {"name": name, "conclusion": conclusion, **(done if conclusion else unfinished)}

    github = bridge.github()
    bridge.api.checks = [check("lint", "success"), check("test", None)]
    await github.look()
    assert not bridge.seen("checks_completed")
    bridge.api.checks = [
        check("lint", "success"),
        check("test", "failure"),
        check("skip", "skipped"),
    ]
    await github.look()
    await github.look()
    # They ran again.
    bridge.api.checks = [check("lint", "success"), check("test", "success", ago(seconds=-5))]
    await github.look()
    completed = [event.data for event in bridge.seen("checks_completed")]
    assert [(data["conclusion"], data["failed"], data["sha"]) for data in completed] == [
        ("failure", "test (failure)", "abc"),
        ("success", None, "abc"),
    ]


async def test_a_look_that_failed_is_made_up_for(bridge: Bridge) -> None:
    bridge.api.timeline.append(comment(2))
    bridge.api.is_down = True
    with pytest.raises(httpx.HTTPStatusError):
        await bridge.github().look()
    bridge.api.is_down = False
    # Even after a restart.
    await bridge.github().look()
    assert len(bridge.seen("commented")) == 1
