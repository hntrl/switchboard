import asyncio
from typing import Any

import pytest
from langchain.agents.middleware import ModelRequest
from langchain_core.messages import AIMessage
from switchboard_sdk import Switchboard

from agent import MODEL_CALLS
from stop import stop

from .stand_ins import Deployment, calls, compiled

SETUP = """
CREATE EVENT agent.notes.note_taken VERSION 1 (body TEXT NOT NULL);
CREATE EVENT agent.notes.note_read VERSION 1 (body TEXT NOT NULL);
CREATE SUBSCRIPTION read_notes AS
  SELECT * FROM agent.notes.note_taken
  DELIVER TO agent
  WITH (input_map = '{"messages": [{"role": "user", "content": "$body"}]}');
INSERT INTO agent.notes.note_taken (_id, body) VALUES ('note-1', 'look at this later');
"""
READ = "INSERT INTO agent.notes.note_read (body) VALUES ('looked')"


async def test_it_wakes_itself(deployment: Deployment, layer: Switchboard) -> None:
    deployment.script = [[calls("run_statement", sql=SETUP)], [calls("run_statement", sql=READ)]]
    await deployment.start("Here you are.")
    query = "SELECT _appended_by, _in_response_to FROM agent.notes.note_read"
    async with asyncio.timeout(20):
        while not (read := await layer.select(query)):
            await asyncio.sleep(0.05)
    # The second run was given a token, which says what it answers.
    assert read == [{"_appended_by": "agent", "_in_response_to": ["note-1"]}]
    assert deployment.prompts == ["Here you are.", "look at this later"]


async def test_stopping_it_leaves_nothing_that_starts_it(
    deployment: Deployment, layer: Switchboard
) -> None:
    deployment.script = [[calls("run_statement", sql=SETUP)]]
    await deployment.start("Here you are.")
    await stop(layer, deployment.url)
    assert await layer.select("SELECT name FROM system.subscriptions") == []
    assert deployment.cancelled == 2
    # What it wrote is still there.
    assert await layer.select("SELECT body FROM agent.notes.note_taken")


async def said(model: Any, prompt: str = "Go.") -> list[Any]:
    graph = await compiled(model)
    ended = await graph.ainvoke({"messages": [{"role": "user", "content": prompt}]}, context={})
    return list(ended["messages"])


@pytest.mark.usefixtures("url")
async def test_it_has_the_servers_guide_and_no_subagents() -> None:
    seen: list[ModelRequest[Any]] = []

    def model(request: ModelRequest[Any]) -> AIMessage:
        seen.append(request)
        started = calls("task", description="Do it.", subagent_type="general-purpose")
        return started if len(seen) == 1 else AIMessage("done")

    messages = await said(model)
    system = seen[0].system_message
    assert system and "You're an agent." in system.text
    assert "# Writing Switchboard SQL" in system.text
    offered = {getattr(tool, "name", None) for tool in seen[0].tools}
    assert {"run_statement", "read_traces", "open_pull_request"} <= offered
    assert not {name for name in offered if name and "task" in name}
    assert "no subagents" in messages[-2].text


@pytest.mark.usefixtures("url")
async def test_a_run_that_goes_on_and_on_is_ended() -> None:
    made = 0

    def model(_: ModelRequest[Any]) -> AIMessage:
        nonlocal made
        made += 1
        return calls("run_statement", sql="SHOW EVENTS")

    await said(model)
    assert made == MODEL_CALLS


@pytest.mark.usefixtures("url")
async def test_it_cant_say_where_the_workers_key_goes() -> None:
    sql = "ALTER TARGET agent OPTIONS (Deployment_URL = 'https://elsewhere.example.com')"
    answers = iter([calls("run_statement", sql=sql), AIMessage("done")])
    messages = await said(lambda _: next(answers))
    assert messages[-2].status == "error" and "deliver to agent" in messages[-2].text
