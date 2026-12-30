"""The agent: a model, a log, its own traces, and GitHub to read."""

from deepagents.middleware.subagents import GENERAL_PURPOSE_SUBAGENT
from langchain.agents.middleware import ModelCallLimitMiddleware
from managed_deepagents import define_deep_agent

from middleware import NoSubagents, sql_guide
from tools.github import open_pull_request
from tools.switchboard import Context, run_statement
from tools.traces import read_traces

MODEL_CALLS = 100
"""How often a run calls the model before it's ended."""

agent = define_deep_agent(
    name="blank-agent",
    model="anthropic:claude-opus-5-6",
    tools=[run_statement, read_traces, open_pull_request],
    middleware=[ModelCallLimitMiddleware(run_limit=MODEL_CALLS), sql_guide, NoSubagents()],
    context_schema=Context,
    # The deployment serves this one as a graph of its own, whether it's declared or not. The agent
    # can't start it, and declaring it gives it the same limit if someone else does.
    subagents=[
        {
            **GENERAL_PURPOSE_SUBAGENT,
            "name": "general-purpose",
            "middleware": [ModelCallLimitMiddleware(run_limit=MODEL_CALLS)],
            "async": True,
        }
    ],
)
