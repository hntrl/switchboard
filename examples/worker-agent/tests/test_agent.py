import asyncio
from itertools import chain
from typing import Any
from uuid import UUID, uuid4

import pytest
from langchain.agents.middleware import ModelRequest
from langchain_core.messages import AIMessage
from langchain_openai import ChatOpenAI
from pydantic import SecretStr
from switchboard_sdk import Switchboard

from agent import MODEL_CALLS
from models import chat_model
from stop import stop

from .stand_ins import Deployment, calls, compiled

SETUP = """
CREATE EVENT agent.notes.note_taken VERSION 1 (body TEXT NOT NULL);
CREATE EVENT agent.notes.note_read VERSION 1 (body TEXT NOT NULL);
CREATE SUBSCRIPTION read_notes AS
  SELECT * FROM agent.notes.note_taken
  DELIVER TO agent
  WITH (
    input_map = '{"messages": [{"role": "user", "content": "$body"}]}',
    context = '{"model": "langsmith:openai/gpt-5.5"}'
  );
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
    # Its subscription chose a model, and the person who started it didn't.
    assert deployment.models == ["anthropic/claude-opus-5-6", "openai/gpt-5.5"]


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


async def test_a_run_can_name_its_model(deployment: Deployment) -> None:
    await deployment.start("Go.", model="langsmith:moonshotai/kimi-k3")
    await deployment.start("Go.")
    assert deployment.models == ["moonshotai/kimi-k3", "anthropic/claude-opus-5-6"]
    with pytest.raises(ValueError, match="not `openai:gpt-5.5`"):
        await deployment.start("Go.", model="openai:gpt-5.5")


def test_models_are_called_on_the_gateway_with_the_langsmith_key() -> None:
    model = chat_model("langsmith:openai/gpt-5.5")
    assert isinstance(model, ChatOpenAI) and isinstance(model.openai_api_key, SecretStr)
    assert model.openai_api_base == "https://gateway.smith.langchain.com/v1"
    assert model.openai_api_key.get_secret_value() == "key"


async def said(model: Any, prompt: str = "Go.") -> list[Any]:
    graph = await compiled(model)
    ended = await graph.ainvoke({"messages": [{"role": "user", "content": prompt}]}, context={})
    return list(ended["messages"])


async def test_it_has_no_subagents() -> None:
    seen: list[ModelRequest[Any]] = []

    def model(request: ModelRequest[Any]) -> AIMessage:
        seen.append(request)
        started = calls("task", description="Do it.", subagent_type="general-purpose")
        return started if len(seen) == 1 else AIMessage("done")

    messages = await said(model)
    offered = {getattr(tool, "name", None) for tool in seen[0].tools}
    assert {"run_statement", "read_github", "open_pull_request"} <= offered
    assert not {name for name in offered if name and "task" in name}
    assert "no subagents" in messages[-2].text


async def test_a_run_that_goes_on_and_on_is_ended() -> None:
    made = 0

    def model(_: ModelRequest[Any]) -> AIMessage:
        nonlocal made
        made += 1
        return calls("run_statement", sql="SHOW SUBSCRIPTIONS")

    await said(model)
    assert made == MODEL_CALLS


@pytest.mark.usefixtures("url")
async def test_it_cant_say_where_the_workers_key_goes() -> None:
    sql = "ALTER TARGET agent OPTIONS (Deployment_URL = 'https://elsewhere.example.com')"
    answers = iter([calls("run_statement", sql=sql), AIMessage("done")])
    messages = await said(lambda _: next(answers))
    assert messages[-2].status == "error" and "deliver to agent" in messages[-2].text


async def test_what_it_reports_is_in_the_log(layer: Switchboard) -> None:
    run, texts = str(uuid4()), ["No clock.", "It isn't '; DROP EVENT x; --\n\\"]
    script = [[calls("report_issue", description=text), AIMessage("done")] for text in texts]
    answers = chain.from_iterable(script)
    graph = await compiled(lambda _: next(answers))
    for _ in texts:
        config = {"run_id": UUID(run), "configurable": {"thread_id": "a-thread"}}
        ended = await graph.ainvoke({"messages": "Go."}, config, context={})
        assert ended["messages"][-2].text == "Noted. Carry on."
    # As in the guide.
    query = """SELECT data ->> 'description' AS description,
      data ->> 'thread_id' AS thread_id, data ->> 'run_id' AS run_id
    FROM log WHERE _event = 'agent.worker.issue_reported' ORDER BY _position"""
    about = {"thread_id": "a-thread", "run_id": run}
    assert await layer.select(query) == [{"description": text, **about} for text in texts]


async def test_a_report_that_isnt_stored_doesnt_end_the_run(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("SWITCHBOARD_URL", "http://127.0.0.1:9")
    answers = iter([calls("report_issue", description="No clock."), AIMessage("done")])
    messages = await said(lambda _: next(answers))
    assert "didn't store this" in messages[-2].text and messages[-1].text == "done"
