"""What Switchboard delivers, posted here by worker.py. Each starts a run on the thread it names."""

import json
import logging
import os
from secrets import compare_digest
from typing import Any, cast
from uuid import NAMESPACE_URL, uuid5

from managed_deepagents import (
    HttpChannelInboundMessage,
    HttpChannelParseResult,
    HttpChannelPostInput,
    HttpChannelRequest,
    HttpPostedMessage,
    JsonValue,
    channels,
)

from log import error_of, record_end
from state import Run
from tools.slack import post

logger = logging.getLogger(__name__)


def verify(request: HttpChannelRequest) -> bool:
    given = request.request.headers.get("switchboard-secret", "")
    return compare_digest(given.encode(), os.environ["SWITCHBOARD_CHANNEL_SECRET"].encode())


def parse(request: HttpChannelRequest) -> HttpChannelParseResult:
    """A delivery's thread, and its id. MDA starts nothing for one that its thread already had."""
    delivery = json.loads(request.raw_body)
    [event] = delivery["events"]
    run: Run = {
        "thread": event["thread"],
        "event": event["event"],
        "reply_to": event["reply_to"],
        "owner_message": None,
        "mentioned": False,
    }
    return {
        "type": "message",
        "message": {
            "user_id": "switchboard",
            "thread_id": str(uuid5(NAMESPACE_URL, f"switchboard:{run['thread']}")),
            "delivery_key": delivery["id"],
            "target": cast(JsonValue, run),
        },
        "raw_event": {"prompt": event["prompt"]},
    }


def start(message: HttpChannelInboundMessage, event: JsonValue | None) -> Any:
    """The run's input. Its final message is posted only if a Slack conversation asked for it."""
    run = cast(Run, message["target"])
    prompt = cast(dict[str, str], event)["prompt"]
    started = {"messages": [{"role": "user", "content": prompt}], "switchboard": run}
    return [{"input": started, "auto_post": _asked_in_slack(run)}]


async def answer(given: HttpChannelPostInput) -> HttpPostedMessage:
    """Posts a run's final message in the Slack thread that asked."""
    run = cast(Run, given["target"])
    if given["type"] != "content" or not isinstance(given["content"], str) or not run["reply_to"]:
        raise ValueError("only text can go back to a thread that asked")
    return {"id": await post(f"*{run['thread']}* finished:\n{given['content']}", run["reply_to"])}


async def failed(error: Exception, target: JsonValue) -> None:
    """Has the log say that a run failed, and why if it could, and tells who asked for it."""
    run, run_id = cast(Run, target), getattr(error, "run_id", "")
    why = "it ended early, and the deployment's logs say why"
    try:
        # A run says itself what its model failed with, and that stays. One that crashed can't.
        await record_end(run, run_id, error=why)
        why = await error_of(run_id) or why
    except Exception:
        logger.exception("couldn't record that %s failed", run["thread"])
    if run["reply_to"] and _asked_in_slack(run):
        await post(f"*{run['thread']}* failed: {why[:300]}", run["reply_to"])


def _asked_in_slack(run: Run) -> bool:
    # What another task asked for reaches it through sql/routes.sql.
    return (run["reply_to"] or "").startswith("slack:")


channel = channels.http(
    provider="switchboard",
    verify=verify,
    parse=parse,
    input=start,
    post=answer,
    on_error=failed,
    # A busy thread takes nothing, and the worker tries again. By default MDA would accept the
    # delivery and hold it in memory, where a restart loses it.
    multitask_strategy="reject",
)
