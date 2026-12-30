"""What a run is told about itself, beside its message."""

from typing import Any, NotRequired, TypedDict

from langchain.agents.middleware import AgentState


class Run(TypedDict):
    """What sql/routes.sql puts in a run's state."""

    thread: str
    """The thread the run is on."""
    event: str
    """The `_id` of the event that started it."""
    reply_to: str | None
    """The thread that gets its final message, if any."""
    owner_message: str | None
    """The owner's Slack message, slack:<channel>:<ts>, if that's what started it."""


class HandlerState(AgentState[Any]):
    # A run that Switchboard didn't start has none.
    switchboard: NotRequired[Run]
