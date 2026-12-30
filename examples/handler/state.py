"""What a run is told about itself, beside its message."""

from typing import Any, NotRequired, TypedDict

from langchain.agents.middleware import AgentState


class Run(TypedDict):
    """What the channel that started a run puts in its state."""

    thread: str
    """The thread the run is on."""
    event: str | None
    """The `_id` of the event that started it, if Switchboard did."""
    reply_to: str | None
    """The thread that gets its final message, if any."""
    owner_message: str | None
    """The owner's Slack message, slack:<channel>:<ts>, if that's what started it."""
    mentioned: bool
    """Whether that message @-mentions the handler."""


class HandlerState(AgentState[Any]):
    # A run that no channel started has none.
    switchboard: NotRequired[Run]
