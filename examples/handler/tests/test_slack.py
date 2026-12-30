from collections.abc import AsyncIterator, Sequence
from typing import Any

import pytest
from langchain.agents import create_agent
from langchain.tools import ToolRuntime
from langchain_core.language_models import BaseChatModel
from langchain_core.messages import AIMessage, BaseMessage, HumanMessage, ToolMessage
from langchain_core.outputs import ChatGeneration, ChatResult
from langchain_core.tools import BaseTool
from pydantic import Field
from slack_sdk.web.async_client import AsyncWebClient
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route

from middleware import NUDGE, Conversation
from tools import slack
from tools.slack import react_in_slack, reply_in_slack, slack_post_message

from .conftest import CHANNEL
from .stand_ins import served

THREAD = f"slack:{CHANNEL}:100.1"
OWNER = f"slack:{CHANNEL}:100.2"
QUIET = ("no_reply_needed", {"reason": "routine"})


def run(thread: str = THREAD, owner_message: str | None = None) -> dict[str, Any]:
    return {"thread": thread, "event": "e", "reply_to": None, "owner_message": owner_message}


@pytest.fixture
async def calls(monkeypatch: pytest.MonkeyPatch) -> AsyncIterator[list[tuple[str, Any]]]:
    """What the tools ask of Slack's Web API."""
    calls: list[tuple[str, Any]] = []

    async def answer(request: Request) -> Response:
        json = request.headers.get("content-type", "").startswith("application/json")
        body = await request.json() if json else dict(request.query_params)
        assert request.headers["authorization"] == "Bearer token"
        calls.append((request.path_params["method"], body))
        refused = {"unknown": "invalid_name", "eyes": "already_reacted"}.get(body.get("name", ""))
        if refused:
            return JSONResponse({"ok": False, "error": refused})
        return JSONResponse({"ok": True, "channel": body["channel"], "ts": "300.1"})

    api = Starlette(routes=[Route("/{method}", answer, methods=["POST"])])
    async with served(api) as url:
        monkeypatch.setattr(slack, "slack", lambda: AsyncWebClient("token", base_url=f"{url}/"))
        monkeypatch.setenv("HANDLER_CHANNEL_ID", CHANNEL)
        yield calls


async def use(tool: BaseTool, state: dict[str, Any], **given: Any) -> ToolMessage:
    runtime: Any = ToolRuntime(
        state={"messages": [], "switchboard": state},
        context=None,
        config={},
        stream_writer=lambda _: None,
        tool_call_id="1",
        store=None,
    )
    call = {"type": "tool_call", "id": "1", "name": tool.name, "args": given | {"runtime": runtime}}
    answer = await tool.ainvoke(call)
    assert isinstance(answer, ToolMessage)
    return answer


class Model(BaseChatModel):
    """Says what it's given, one answer at a time, and keeps what it saw."""

    answers: list[AIMessage]
    prompts: list[list[BaseMessage]] = Field(default_factory=list)
    offered: list[str] = Field(default_factory=list)

    @property
    def _llm_type(self) -> str:
        return "scripted"

    def bind_tools(self, tools: Sequence[Any], **_: Any) -> Any:
        self.offered[:] = [tool.name for tool in tools]
        return self

    def _generate(self, messages: list[BaseMessage], *_: Any, **__: Any) -> ChatResult:
        self.prompts.append(messages)
        return ChatResult(generations=[ChatGeneration(message=self.answers.pop(0))])


async def ran(state: dict[str, Any], *answers: str | tuple[str, dict[str, Any]]) -> Any:
    """Runs an agent whose model answers with these texts and tool calls."""
    model = Model(
        answers=[
            AIMessage(answer)
            if isinstance(answer, str)
            else AIMessage("", tool_calls=[{"name": answer[0], "args": answer[1], "id": str(i)}])
            for i, answer in enumerate(answers)
        ]
    )
    agent: Any = create_agent(model, slack.SLACK_TOOLS, middleware=[Conversation()])
    ended = await agent.ainvoke({"messages": [HumanMessage("hi")], "switchboard": state})
    assert not model.answers
    return model, ended["messages"]


async def test_they_write_where_the_run_is(calls: list[tuple[str, Any]]) -> None:
    dm = run("slack:D0OWNER:1.1", "slack:D0OWNER:1.2")
    await use(reply_in_slack, dm, text="done")
    await use(react_in_slack, dm, emoji="tada")
    posted = await use(slack_post_message, run("ops"), text="stuck")
    assert posted.text == f"slack:{CHANNEL}:300.1"
    more = await use(slack_post_message, run("github:acme/app#7"), text="more", thread_ts="300.1")
    assert more.text == f"slack:{CHANNEL}:300.1"
    assert calls == [
        ("chat.postMessage", {"channel": "D0OWNER", "thread_ts": "1.1", "text": "done"}),
        ("reactions.add", {"channel": "D0OWNER", "timestamp": "1.2", "name": "tada"}),
        ("chat.postMessage", {"channel": CHANNEL, "text": "stuck"}),
        ("chat.postMessage", {"channel": CHANNEL, "thread_ts": "300.1", "text": "more"}),
    ]


async def test_they_ping_people_and_nobody_else(calls: list[tuple[str, Any]]) -> None:
    text = "<!here> <!subteam^S01|@oncall> <!subteam^S01> <!channel|everyone> <@U0OWNER>"
    await use(reply_in_slack, run(), text=text)
    assert calls[0][1]["text"] == "@here @oncall @group @channel <@U0OWNER>"


async def test_they_write_nowhere_else(calls: list[tuple[str, Any]]) -> None:
    for tool, state in [
        (reply_in_slack, run("slack:C0ELSEWHERE:1.1")),
        (reply_in_slack, run("task:fix")),
        (slack_post_message, run("task:fix")),
        (slack_post_message, run()),
    ]:
        assert (await use(tool, state, text="hi")).status == "error"
    assert (await use(react_in_slack, run(), emoji="tada")).status == "error"
    assert not calls


async def test_a_refusal_of_slacks_reaches_the_model(calls: list[tuple[str, Any]]) -> None:
    refused = await use(react_in_slack, run(owner_message=OWNER), emoji="unknown")
    assert refused.status == "error" and "invalid_name" in refused.text
    # It's there, which is what was asked for.
    assert (await use(react_in_slack, run(owner_message=OWNER), emoji="eyes")).status == "success"


async def test_each_thread_is_offered_what_works_there(calls: list[tuple[str, Any]]) -> None:
    conversation, _ = await ran(run(), QUIET, "")
    assert conversation.offered == ["reply_in_slack", "react_in_slack", "no_reply_needed"]
    for thread in ("ops", "github:acme/app#7"):
        elsewhere, _ = await ran(run(thread), "handed over")
        assert elsewhere.offered == ["slack_post_message"]
    task, messages = await ran(run("task:fix"), "It's fixed")
    assert not task.offered and messages[-1].text == "It's fixed"
    assert not calls


async def test_a_run_that_answers_isnt_nudged(calls: list[tuple[str, Any]]) -> None:
    model, _ = await ran(run(owner_message=OWNER), ("reply_in_slack", {"text": "On it"}), "Bye")
    assert len(model.prompts) == 2
    assert [body["text"] for _, body in calls] == ["On it"]


async def test_a_task_update_can_be_left_unsaid(calls: list[tuple[str, Any]]) -> None:
    model, _ = await ran(run(), QUIET, "")
    assert len(model.prompts) == 2 and not calls


async def test_the_owner_always_gets_an_answer(calls: list[tuple[str, Any]]) -> None:
    owner = run(owner_message=OWNER)
    # Refused, so it hasn't answered yet.
    model, messages = await ran(owner, QUIET, "Hm", ("reply_in_slack", {"text": "Yes"}), "")
    [refused, _] = [message for message in messages if isinstance(message, ToolMessage)]
    assert refused.status == "error" and "waiting" in refused.text
    assert [message.text for message in model.prompts[2][-2:]] == ["Hm", NUDGE]
    assert [body["text"] for _, body in calls] == ["Yes"]
    # The nudge isn't something the thread remembers.
    assert NUDGE not in [message.text for message in messages]


async def test_what_it_said_is_posted_when_nudging_doesnt_help(
    calls: list[tuple[str, Any]],
) -> None:
    model, _ = await ran(run(owner_message=OWNER), "It's version 3", "", "")
    assert len(model.prompts) == 3
    assert calls == [
        ("chat.postMessage", {"channel": CHANNEL, "thread_ts": "100.1", "text": "It's version 3"})
    ]
