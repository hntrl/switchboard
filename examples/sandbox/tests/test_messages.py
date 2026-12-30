from pathlib import Path
from typing import Any

import httpx

from .conftest import bridge
from .stand_ins import FakeGitHub, FakeSlack, until


async def poll(client: httpx.AsyncClient, cursor: str | None) -> Any:
    params = {"name": "message.posted", "cursor": cursor, "maxEvents": 2}
    answer = await client.post(
        "/slack",
        json={"jsonrpc": "2.0", "id": 1, "method": "events/poll", "params": params},
        headers={"accept": "application/json, text/event-stream"},
    )
    return answer.json()["result"]


def texts(page: Any) -> list[str]:
    return [event["data"]["text"] for event in page["events"]]


async def test_messages_come_in_once_and_in_pages(tmp_path: Path, github: FakeGitHub) -> None:
    slack = FakeSlack()
    async with bridge(tmp_path, github, slack) as (client, _):
        start = (await poll(client, None))["cursor"]
        await slack.send("1.1", "one")
        await slack.send("1.1", "one", "again")
        await slack.send("1.2", "an edit", subtype="message_changed")
        await slack.send("1.3", "an agent", user="U0AGENT", bot_id="B0AGENT")
        await slack.send("1.4", "two", thread_ts="1.1")
        forwarded = {"author_name": "Ann", "from_url": "https://x.slack.com/1", "text": "hello"}
        file = {"name": "a.png", "permalink": "https://x.slack.com/f"}
        await slack.send("1.5", "three", attachments=[forwarded], files=[file])
        first = await poll(client, start)
        second = await poll(client, first["cursor"])
    assert (texts(first), first["hasMore"]) == (["one", "two"], True)
    assert (texts(second), second["hasMore"]) == (["three"], False)
    assert [event["data"]["thread_ts"] for event in first["events"]] == ["1.1", "1.1"]
    assert second["events"][0]["data"]["quoted"] == (
        "Ann\nhttps://x.slack.com/1\nhello\n\nFile a.png: https://x.slack.com/f"
    )


async def test_a_new_connection_takes_over(tmp_path: Path, github: FakeGitHub) -> None:
    slack = FakeSlack()
    async with bridge(tmp_path, github, slack) as (client, _):
        cursor = (await poll(client, None))["cursor"]
        [old] = await until("a connection", lambda: slack.sockets or None)
        await old.send_json({"type": "disconnect", "reason": "refresh_requested"})
        await until("a new connection", lambda: slack.sockets[-1] is not old)
        await slack.send("2.1", "after")
        assert texts(await poll(client, cursor)) == ["after"]
