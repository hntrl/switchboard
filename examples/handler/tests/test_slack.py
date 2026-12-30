from collections.abc import Sequence
from typing import Any, cast

import pytest
from langchain.agents import create_agent
from langchain.tools import ToolRuntime
from langchain_core.language_models import BaseChatModel
from langchain_core.messages import AIMessage, BaseMessage, HumanMessage, ToolMessage
from langchain_core.outputs import ChatGeneration, ChatResult
from langchain_core.tools import BaseTool
from managed_deepagents import SlackFile, SlackMessageEvent
from pydantic import Field

from channels.slack import channel
from middleware import NUDGE, Conversation
from tools import slack as slack_tools
from tools.slack import react_in_slack, reply_in_slack, slack_post_message

from .conftest import CHANNEL
from .stand_ins import FakeSlack

THREAD = f"slack:{CHANNEL}:100.1"
OWNER = f"slack:{CHANNEL}:100.2"
QUIET = ("no_reply_needed", {"reason": "routine"})


def run(thread: str = THREAD, owner_message: str | None = OWNER, **more: Any) -> dict[str, Any]:
    told = {"event": None, "reply_to": None, "owner_message": owner_message, "mentioned": False}
    return {"thread": thread, **told, **more}


@pytest.fixture
def calls(slack: FakeSlack) -> list[tuple[str, Any]]:
    """What the tools ask of Slack's Web API."""
    return slack.calls


def said(key: str, text: str = "hi", **more: Any) -> Any:
    """What the channel starts for a message."""
    event = {
        "delivery_id": "d",
        "channel_id": CHANNEL,
        "user_id": "U0OWNER",
        "message_ts": "100.2",
        "thread_ts": "100.1",
        "payload": {},
        **more,
    }
    handlers: Any = channel.on_event
    message: Any = SlackMessageEvent(key=cast(Any, key), text=text, **event)
    return handlers[key](message, cast(Any, None))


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
    agent: Any = create_agent(model, slack_tools.SLACK_TOOLS, middleware=[Conversation()])
    ended = await agent.ainvoke({"messages": [HumanMessage("hi")], "switchboard": state})
    assert not model.answers
    return model, ended["messages"]


async def test_only_the_owners_messages_start_a_run(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("OWNER_SLACK_USER_ID", "U0OWNER")
    monkeypatch.setenv("HANDLER_CHANNEL_ID", CHANNEL)
    [started] = said("message", "fix it")
    assert started["auto_post"] is False
    assert started["input"]["switchboard"] == run()
    [prompt] = [message["content"] for message in started["input"]["messages"]]
    assert prompt.endswith("\n\nfix it") and THREAD in prompt
    [mention] = said("mention")
    assert mention["input"]["switchboard"]["mentioned"]
    # What a run in a DM ends with is the answer.
    [direct] = said("directMessage", channel_id="D0OWNER")
    assert direct["auto_post"] is True
    [file] = said("message", "", files=(SlackFile("F1"),), payload={"subtype": "file_share"})
    assert file["input"]["messages"][0]["content"].endswith("(sent 1 file)")
    assert said("message", user_id="U0OTHER") is None
    assert said("directMessage", user_id="U0OTHER", channel_id="D0OTHER") is None
    assert said("mention", channel_id="C0ELSEWHERE") is None
    assert said("message", payload={"subtype": "message_changed"}) is None


async def test_they_write_where_the_run_is(calls: list[tuple[str, Any]]) -> None:
    await use(reply_in_slack, run(), text="done")
    await use(react_in_slack, run(), emoji="tada")
    for anywhere in (run("github:acme/app#7"), run("task:fix"), run("slack:D0OWNER:1.1"), run()):
        posted = await use(slack_post_message, anywhere, text="Review: #7")
        assert posted.text == f"slack:{CHANNEL}:300.1"
    more = await use(slack_post_message, run("task:fix"), text="more", thread_ts="300.1")
    assert more.text == f"slack:{CHANNEL}:300.1"
    assert calls == [
        ("chat.postMessage", {"channel": CHANNEL, "thread_ts": "100.1", "text": "done"}),
        ("reactions.add", {"channel": CHANNEL, "timestamp": "100.2", "name": "tada"}),
        *[("chat.postMessage", {"channel": CHANNEL, "text": "Review: #7"})] * 4,
        ("chat.postMessage", {"channel": CHANNEL, "thread_ts": "300.1", "text": "more"}),
    ]


async def test_they_ping_people_and_nobody_else(calls: list[tuple[str, Any]]) -> None:
    text = "<!here> <!subteam^S01|@oncall> <!subteam^S01> <!channel|everyone> <@U0OWNER>"
    await use(reply_in_slack, run(), text=text)
    assert calls[0][1]["text"] == "@here @oncall @group @channel <@U0OWNER>"


async def test_they_write_nowhere_else(calls: list[tuple[str, Any]]) -> None:
    for tool, state in [
        (reply_in_slack, run("slack:C0ELSEWHERE:1.1")),
        (reply_in_slack, run("slack:D0OWNER:1.1")),
        (reply_in_slack, run("task:fix")),
    ]:
        assert (await use(tool, state, text="hi")).status == "error"
    assert (await use(react_in_slack, run(owner_message=None), emoji="tada")).status == "error"
    assert not calls


async def test_a_refusal_of_slacks_reaches_the_model(calls: list[tuple[str, Any]]) -> None:
    refused = await use(react_in_slack, run(), emoji="unknown")
    assert refused.status == "error" and "invalid_name" in refused.text
    # It's there, which is what was asked for.
    assert (await use(react_in_slack, run(), emoji="eyes")).status == "success"


async def test_each_thread_is_offered_what_works_there(calls: list[tuple[str, Any]]) -> None:
    conversation, _ = await ran(run(), QUIET, "")
    assert conversation.offered == [tool.name for tool in slack_tools.SLACK_TOOLS]
    for elsewhere in ("task:fix", "github:acme/app#7", "slack:D0OWNER:1.1"):
        other, messages = await ran(run(elsewhere), "It's fixed")
        assert other.offered == ["slack_post_message"] and messages[-1].text == "It's fixed"
    assert not calls


async def test_a_run_that_answers_isnt_nudged(calls: list[tuple[str, Any]]) -> None:
    model, _ = await ran(run(), ("reply_in_slack", {"text": "On it"}), "Bye")
    assert len(model.prompts) == 2
    assert [body["text"] for _, body in calls] == ["On it"]


async def test_a_message_can_go_without_an_answer(calls: list[tuple[str, Any]]) -> None:
    model, _ = await ran(run(), QUIET, "")
    assert len(model.prompts) == 2 and not calls


async def test_a_mention_always_gets_an_answer(calls: list[tuple[str, Any]]) -> None:
    owner = run(mentioned=True)
    # Refused, so it hasn't answered yet.
    model, messages = await ran(owner, QUIET, "Hm", ("reply_in_slack", {"text": "Yes"}), "")
    [refused, _] = [message for message in messages if isinstance(message, ToolMessage)]
    assert refused.status == "error" and "waiting" in refused.text
    assert [message.text for message in model.prompts[2][-2:]] == ["Hm", NUDGE]
    # The first says it has seen it.
    assert calls[0] == ("reactions.add", {"channel": CHANNEL, "timestamp": "100.2", "name": "eyes"})
    assert [body["text"] for _, body in calls[1:]] == ["Yes"]
    # The nudge isn't something the thread remembers.
    assert NUDGE not in [message.text for message in messages]


async def test_what_it_said_is_posted_when_nudging_doesnt_help(
    calls: list[tuple[str, Any]],
) -> None:
    model, _ = await ran(run(), "It's version 3", "", "")
    assert len(model.prompts) == 3
    assert calls == [
        ("chat.postMessage", {"channel": CHANNEL, "thread_ts": "100.1", "text": "It's version 3"})
    ]
