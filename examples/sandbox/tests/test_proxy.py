import json
from collections.abc import AsyncIterator
from typing import Any

import httpx
import pytest
from switchboard_langgraph import TARGET_TYPE
from switchboard_sdk import Switchboard

from proxy import proxy

from .stand_ins import served

DEFINE = "CREATE EVENT note.written VERSION 1 (text TEXT NOT NULL)"
WRITE = "INSERT INTO note.written (text) VALUES ('hi')"


@pytest.fixture
async def outside(url: str) -> AsyncIterator[httpx.AsyncClient]:
    async with served(proxy(url, "agent-token", "observer-token")) as behind:
        async with httpx.AsyncClient(base_url=behind) as http:
            yield http


async def call(
    http: httpx.AsyncClient, token: str, method: str, run: str = "", **params: Any
) -> httpx.Response:
    headers = {
        **({"switchboard-token": run} if run else {}),
        "authorization": f"Bearer {token}",
        "accept": "application/json, text/event-stream",
        "mcp-method": method,
        "mcp-name": params.get("name", ""),
    }
    body = {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}
    return await http.post("/mcp", json=body, headers=headers)


async def run(http: httpx.AsyncClient, token: str, sql: str) -> httpx.Response:
    return await call(http, token, "tools/call", name="run_statement", arguments={"sql": sql})


async def live(http: httpx.AsyncClient, token: str, sql: str) -> Any:
    """The first result of a live read, or why there's none."""
    headers = {"authorization": f"Bearer {token}"}
    async with http.stream("GET", "/live", params={"sql": sql}, headers=headers) as answer:
        if answer.is_error:
            await answer.aread()
            return answer.text
        async for line in answer.aiter_lines():
            if line.startswith("data:"):
                return json.loads(line.removeprefix("data:"))["rows"]


async def test_the_agent_can_do_anything(url: str, outside: httpx.AsyncClient) -> None:
    assert (await run(outside, "agent-token", f"{DEFINE}; {WRITE}")).status_code == 200
    async with Switchboard(url) as layer:
        [row] = await layer.select("SELECT _appended_by, text FROM note.written")
    assert row == {"_appended_by": "agent", "text": "hi"}


async def test_a_run_writes_as_itself_and_can_come_back(
    url: str, outside: httpx.AsyncClient
) -> None:
    async with Switchboard(url) as layer:
        await layer.run_statement(
            f"{TARGET_TYPE}; {DEFINE};"
            " CREATE TARGET agent TYPE langgraph"
            " OPTIONS (deployment_url = 'http://127.0.0.1:1', assistant = 'a');"
            " CREATE SUBSCRIPTION notes AS SELECT * FROM note.written PARTITION BY text"
            f" DELIVER TO agent; {WRITE}"
        )
        [lease] = await layer.take("notes", lease=60, wait=5)
        again = "CREATE SUBSCRIPTION mine AS SELECT * FROM note.written DELIVER TO CURRENT"
        sql = f"INSERT INTO note.written (text) VALUES ('done'); {again}"
        statement = {"name": "run_statement", "arguments": {"sql": sql}}
        answer = await call(outside, "agent-token", "tools/call", lease.token, **statement)
        assert not answer.json()["result"]["isError"], answer.text
        [done] = await layer.select("SELECT _in_response_to FROM note.written WHERE text = 'done'")
        assert done["_in_response_to"]
        assert len(await layer.select("SELECT name FROM system.subscriptions")) == 2


async def test_the_observer_sees_everything_and_writes_nothing(
    url: str, outside: httpx.AsyncClient
) -> None:
    await run(outside, "agent-token", f"{DEFINE}; {WRITE}")
    listed = (await call(outside, "observer-token", "events/list")).text
    assert "note.written" in listed and "system." in listed
    polled = await call(outside, "observer-token", "events/poll", name="note.written", cursor="0")
    assert '"text":"hi"' in polled.text
    read = "SELECT text FROM note.written"
    assert await live(outside, "observer-token", read) == [{"text": "hi"}]

    refused = await run(outside, "observer-token", WRITE)
    assert refused.status_code == 403 and "only reads" in refused.text
    for sql in (WRITE, f"{read}; {WRITE}", "DROP EVENT note.written"):
        assert isinstance(await live(outside, "observer-token", sql), str)
    # A body that two parsers could read differently, and a batch.
    write = {"name": "run_statement", "arguments": {"sql": WRITE}}
    asked = json.dumps({"jsonrpc": "2.0", "id": 1, "params": write})
    headers = {
        "authorization": "Bearer observer-token",
        "accept": "application/json, text/event-stream",
        "content-type": "application/json",
        "mcp-method": "tools/call",
        "mcp-name": "run_statement",
    }
    twice = asked[:-1] + ', "method": "tools/call", "method": "events/list"}'
    batch = f'[{asked[:-1]}, "method": "tools/call"}}]'
    for body in (twice, batch, "nonsense"):
        await outside.post("/mcp", content=body, headers=headers)
    async with Switchboard(url) as layer:
        assert len(await layer.select(read)) == 1


async def test_nobody_else_gets_in(outside: httpx.AsyncClient) -> None:
    for token in ("wrong", "agent-tokens"):
        assert (await run(outside, token, "SHOW EVENTS")).status_code == 401
        headers = {"authorization": f"Bearer {token}"}
        answer = await outside.get("/live", params={"sql": "SELECT 1"}, headers=headers)
        assert answer.status_code == 401
    # What workers use, and webhooks.
    headers = {"authorization": "Bearer agent-token"}
    for path in ("/worker", "/webhooks/mcp"):
        assert (await outside.post(path, headers=headers)).status_code == 404


def test_the_tokens_have_to_differ() -> None:
    for agent, observer in (("", "a"), ("a", ""), ("a", "a")):
        with pytest.raises(ValueError):
            proxy("http://127.0.0.1:7922", agent, observer)
