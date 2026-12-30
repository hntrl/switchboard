import asyncio
from pathlib import Path

from switchboard_langgraph import TARGET_TYPE
from switchboard_sdk import Switchboard

from prepare import prepare

from .conftest import bridge
from .stand_ins import FakeGitHub, FakeSlack
from .test_github import comment


async def test_the_log_starts_with_two_servers_and_a_target(
    tmp_path: Path, url: str, github: FakeGitHub
) -> None:
    slack = FakeSlack()
    async with bridge(tmp_path, github, slack) as (client, _), Switchboard(url) as layer:
        await layer.run_statement(TARGET_TYPE)
        # As at the first start, and at the next.
        for _ in range(2):
            await prepare(layer, str(client.base_url).rstrip("/"), "https://a.example.com", "it's")
        [target] = await layer.select("SELECT name, options FROM system.targets")
        assert target == {
            "name": "agent",
            "options": {"deployment_url": "https://a.example.com", "assistant": "it's"},
        }
        assert not await layer.select("SELECT name FROM system.subscriptions")
        assert not await layer.select("SELECT name FROM system.projections")

        async with asyncio.timeout(20):
            while await layer.select(
                "SELECT event FROM system.mcp_servers WHERE status <> 'listening'"
            ):
                await asyncio.sleep(0.05)
            await slack.send("1.1", "hello")
            github.timeline.append(comment(2, "looks good"))
            came = ("slack.message.posted", "github.pull_request.commented")
            for event in came:
                while not await layer.select(f"SELECT _id FROM {event}"):
                    await asyncio.sleep(0.05)
