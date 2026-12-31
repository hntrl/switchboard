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
    async with served(proxy(url, "agent-token", "operator-token")) as behind:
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


async def test_both_can_do_anything_under_their_own_name(
    url: str, outside: httpx.AsyncClient
) -> None:
    async with Switchboard(url) as layer:
        await layer.run_statement(DEFINE)
        for name, claimed in (("agent", "operator"), ("operator", "agent")):
            outside.headers["switchboard-caller"] = claimed
            answer = await run(outside, f"{name}-token", WRITE)
            assert not answer.json()["result"]["isError"], answer.text
            read = f"SELECT _appended_by, text FROM note.written WHERE _appended_by = '{name}'"
            rows = [{"_appended_by": name, "text": "hi"}]
            assert await layer.select(read) == rows
            assert await live(outside, f"{name}-token", read) == rows
        assert len(await layer.select("SELECT text FROM note.written")) == 2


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


async def test_nobody_else_gets_in(outside: httpx.AsyncClient) -> None:
    for given in ("", "Bearer", "Bearer wrong", "Bearer agent-tokens", "operator-token"):
        headers = {"authorization": given} if given else {}
        assert (await outside.post("/mcp", json={}, headers=headers)).status_code == 401
        answer = await outside.get("/live", params={"sql": "SELECT 1"}, headers=headers)
        assert answer.status_code == 401
    # What workers use, and webhooks.
    headers = {"authorization": "Bearer agent-token"}
    for path in ("/worker", "/webhooks/mcp"):
        assert (await outside.post(path, headers=headers)).status_code == 404


def test_the_tokens_have_to_differ() -> None:
    for agent, operator in (("", "a"), ("a", ""), ("a", "a")):
        with pytest.raises(ValueError):
            proxy("http://127.0.0.1:7922", agent, operator)
