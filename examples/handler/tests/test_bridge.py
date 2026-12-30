from contextlib import AsyncExitStack
from pathlib import Path
from typing import Any

import httpx
from switchboard_sdk import Switchboard

from .conftest import CHANNEL, Outside, attach, bridge, working
from .stand_ins import Deployment, FakeGitHub, command
from .test_github import SOMEONE, ago

EVENT = "pull_request.commented"


async def call(client: httpx.AsyncClient, method: str, **params: Any) -> Any:
    """A JSON-RPC call to the GitHub server, as Switchboard makes them."""
    answer = await client.post(
        "/github",
        json={"jsonrpc": "2.0", "id": 1, "method": method, "params": params},
        headers={"accept": "application/json, text/event-stream"},
    )
    return answer.json()


async def poll(client: httpx.AsyncClient, cursor: str | None) -> Any:
    return (await call(client, "events/poll", name=EVENT, cursor=cursor, maxEvents=2))["result"]


def bodies(page: Any) -> list[str]:
    return [event["data"]["body"] for event in page["events"]]


async def test_it_says_what_it_cant_do(tmp_path: Path, github: FakeGitHub) -> None:
    async with bridge(tmp_path, github) as (client, _):
        listed = (await call(client, "events/list"))["result"]["events"]
        assert EVENT in [event["name"] for event in listed]
        assert (await call(client, "events/poll", name="nothing"))["error"]["code"] == -32_023
        # A web page can't read it.
        page = {"origin": "https://example.com"}
        assert (await client.post("/github", json={}, headers=page)).status_code == 403


async def test_events_come_in_pages_and_a_cursor_outlives_a_restart(
    tmp_path: Path, github: FakeGitHub, layer: Switchboard
) -> None:
    async with bridge(tmp_path, github) as (client, journal):
        await attach(layer, client)
        cursor = (await poll(client, None))["cursor"]
        for body in ("one", "two", "three"):
            await Outside(layer, journal).pull_request("commented", body=body)
        first = await poll(client, cursor)
        assert (bodies(first), first["hasMore"]) == (["one", "two"], True)
    async with bridge(tmp_path, github) as (client, _):
        second = await poll(client, first["cursor"])
        assert (bodies(second), second["hasMore"]) == (["three"], False)
        assert not second["truncated"]
        assert (await poll(client, "lost.9"))["truncated"]


async def test_nothing_is_lost_while_its_down(
    tmp_path: Path, github: FakeGitHub, layer: Switchboard, deployment: Deployment
) -> None:
    async with AsyncExitStack() as stack:
        async with bridge(tmp_path, github) as (client, _):
            port = client.base_url.port or 0
            await attach(layer, client)
            await stack.enter_async_context(working(layer))

            await command(
                "task", "new", "Land it", "--id", "land", "--thread", f"slack:{CHANNEL}:10.1"
            )
            watch = ("pr", "acme/app#7", "--on", "checks_completed", "--why", "land it")
            await command("watch", *watch, SWITCHBOARD_THREAD="task:land")
            check = {"name": "test", "status": "completed", "conclusion": "failure"}
            github.checks = [check | {"completed_at": ago()}]
            checks = await deployment.run('"failed": "test (failure)"')
            assert checks.switchboard["thread"] == "task:land"
        requested = {"event": "review_requested", "id": 1, "actor": SOMEONE, "created_at": ago()}
        github.timeline.append(requested | {"requested_reviewer": {"login": "owner"}})
        async with bridge(tmp_path, github, port):
            review = await deployment.run("asked to review acme/app#7")
            assert review.switchboard["thread"] == "github:acme/app#7"
