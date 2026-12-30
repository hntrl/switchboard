"""How the agent writes in Slack, as the app that channels/slack.py declares."""

import logging
import os
import re
from collections.abc import Awaitable
from typing import Annotated, Any

from aiohttp import ClientError
from langchain.tools import ToolRuntime, tool
from langchain_core.tools import ToolException
from managed_deepagents import slack as slack_app
from pydantic import Field
from slack_sdk.errors import SlackApiError
from slack_sdk.web.async_client import AsyncWebClient

from state import Run

logger = logging.getLogger(__name__)

Runtime = ToolRuntime[Any, Any]
Text = Annotated[str, Field(min_length=1, description="In Slack's own formatting, mrkdwn.")]


async def slack() -> AsyncWebClient:
    # Runs that no Slack message started have the app's token too.
    return AsyncWebClient(await slack_app.installation_token())


@tool
async def reply_in_slack(text: Text, runtime: Runtime) -> str:
    """Reply in the Slack thread this conversation is. Nothing else you write is posted there."""
    run = _conversation(runtime)
    return f"Posted in {await post(text, run['thread'])}."


@tool
async def react_in_slack(
    emoji: Annotated[str, Field(pattern=r"^[a-z0-9_+'-]+$", description="Its name, like eyes.")],
    runtime: Runtime,
) -> str:
    """React to the owner's message instead of replying, when it needs no words."""
    message = _conversation(runtime)["owner_message"]
    if not message:
        raise ToolException("No message from the owner started this run, so there's none here.")
    await react(emoji, message)
    return f"Reacted with :{emoji}:."


@tool
async def no_reply_needed(
    reason: Annotated[str, Field(min_length=1, description="Why, in a sentence.")],
    runtime: Runtime,
) -> str:
    """Say nothing, when the owner's message isn't for you or needs nothing from you."""
    run = _conversation(runtime)
    if run["mentioned"]:
        raise ToolException("The owner mentioned you and is waiting: use reply_in_slack.")
    logger.info("%s: nothing to say, %s", run["thread"], reason)
    return "Nothing is posted. You're done."


@tool
async def slack_post_message(
    text: Text,
    thread_ts: Annotated[
        str | None,
        Field(pattern=r"^\d+\.\d+$", description="A thread to reply in. A new one without it."),
    ] = None,
) -> str:
    """Post in your Slack channel, from any thread. It gives the name of the Slack thread, which
    `task` takes. To answer in the conversation this is, use reply_in_slack instead."""
    channel = os.environ["HANDLER_CHANNEL_ID"]
    return await post(text, f"slack:{channel}:{thread_ts or ''}")


# The ones that settle a run in a conversation.
ANSWERS = [reply_in_slack, react_in_slack, no_reply_needed]
SLACK_TOOLS = [*ANSWERS, slack_post_message]
for each in SLACK_TOOLS:
    # The model gets to read what went wrong.
    each.handle_tool_error = True


def is_conversation(run: Run | None) -> bool:
    """Whether a run is in the Slack channel, where it answers with its tools. In a DM, what it ends
    with is the answer."""
    return bool(run and run["thread"].startswith("slack:") and not _is_direct(run["thread"]))


async def post(text: str, thread: str) -> str:
    """Posts in a thread, or starts one if it has no ts yet, and gives its name."""
    channel, ts = _place(thread)
    if channel != os.environ["HANDLER_CHANNEL_ID"] and not _is_direct(thread):
        raise ToolException(f"You don't write in {channel}.")
    posted = await _ask(
        (await slack()).chat_postMessage(
            channel=channel, text=_without_broadcasts(text), thread_ts=ts or None
        )
    )
    return f"slack:{channel}:{ts or posted['ts']}"


async def react(emoji: str, message: str) -> None:
    channel, ts = _place(message)
    try:
        await _ask((await slack()).reactions_add(channel=channel, timestamp=ts, name=emoji))
    except ToolException as refused:
        if "already_reacted" not in str(refused):
            raise


async def _ask(call: Awaitable[Any]) -> Any:
    try:
        return await call
    except SlackApiError as error:
        raise ToolException(str(error)) from error
    except (ClientError, TimeoutError) as error:
        raise ToolException(
            f"Slack didn't answer, so it may not have arrived: {error!r}"
        ) from error


def _conversation(runtime: Runtime) -> Run:
    run: Run | None = runtime.state.get("switchboard")
    if not run or not is_conversation(run):
        raise ToolException("This thread isn't a conversation in the Slack channel.")
    return run


def _is_direct(thread: str) -> bool:
    return _place(thread)[0].startswith("D")


def _place(name: str) -> tuple[str, str]:
    """The channel and ts of a slack:<channel>:<ts>."""
    _, channel, ts = name.split(":")
    return channel, ts


def _without_broadcasts(text: str) -> str:
    """Leaves nothing that pings a channel or a group."""
    text = re.sub(r"<!(channel|here|everyone)(\|[^>]*)?>", r"@\1", text)
    return re.sub(r"<!subteam\^\w+(?:\|@?([^>]*))?>", lambda group: f"@{group[1] or 'group'}", text)
