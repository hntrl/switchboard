"""What the owner says in the handler's Slack channel, or in a DM with it."""

import os
from typing import Any

from managed_deepagents import SlackChannelThread, SlackMessageEvent, channels

from state import Run

# Those a person writes. Edits, joins and the like have others.
WRITTEN = (None, "file_share", "thread_broadcast")


def owner_message(event: SlackMessageEvent, _: SlackChannelThread) -> Any:
    """Starts a run with the owner's message. Nobody else's starts one."""
    direct = event.key == "directMessage"
    if (
        event.user_id != os.environ["OWNER_SLACK_USER_ID"]
        or event.payload.get("subtype") not in WRITTEN
        or not (direct or event.channel_id == os.environ["HANDLER_CHANNEL_ID"])
    ):
        return None
    run: Run = {
        "thread": f"slack:{event.channel_id}:{event.thread_ts}",
        "event": None,
        "reply_to": None,
        "owner_message": f"slack:{event.channel_id}:{event.message_ts}",
        "mentioned": event.key == "mention",
    }
    count = len(event.files)
    said = event.text.strip() or f"(sent {count} file{'' if count == 1 else 's'})"
    prompt = f"A Slack message from the owner.\nYour thread: {run['thread']}\n\n{said}"
    started = {"messages": [{"role": "user", "content": prompt}], "switchboard": run}
    # In the channel the agent answers with its tools. A DM is only for it, so what it ends with is
    # the answer.
    return [{"input": started, "auto_post": direct}]


channel = channels.slack(
    app={"name": "Handler", "description": "Looks after your tasks."},
    # Every message in the channel, not only those that mention it.
    trigger_mode="all",
    auto_post=False,
    reactions=False,
    on_event={
        "directMessage": owner_message,
        "mention": owner_message,
        "message": owner_message,
        # It posts no buttons. Without a handler, a click would start a run.
        "interaction": lambda _event, _thread: None,
    },
)
