"""The one agent behind every subscription in sql/routes.sql."""

from deepagents.middleware.subagents import GENERAL_PURPOSE_SUBAGENT
from managed_deepagents import define_deep_agent

from middleware import Commands, Conversation, NoSubagents, Reply, owner_only
from tools.slack import SLACK_TOOLS

agent = define_deep_agent(
    name="handler",
    model="anthropic:claude-opus-5-6",
    tools=SLACK_TOOLS,
    # `Reply` is around the rest, so it sees the error when a model call fails for good.
    middleware=[owner_only, Reply(), Conversation(), NoSubagents(), Commands()],
    # The deployment serves this one as a graph of its own, with the owner's GitHub access. The
    # agent never starts it, and declaring it here keeps everyone else from doing so.
    subagents=[
        {
            **GENERAL_PURPOSE_SUBAGENT,
            "name": "general-purpose",
            "middleware": [owner_only],
            "async": True,
        }
    ],
)
