"""The agent: a model, a log, GitHub to read, and a sandbox with its traces."""

from deepagents.middleware.subagents import GENERAL_PURPOSE_SUBAGENT
from langchain.agents.middleware import ModelCallLimitMiddleware
from managed_deepagents import define_deep_agent

from middleware import NoSubagents, chosen_model
from models import DEFAULT_MODEL
from tools.github import open_pull_request, read_github
from tools.issues import report_issue
from tools.switchboard import Context, run_statement

MODEL_CALLS = 100
"""How often a run calls the model before it's ended."""

agent = define_deep_agent(
    name="worker-agent",
    model=DEFAULT_MODEL,
    tools=[run_statement, read_github, open_pull_request, report_issue],
    middleware=[
        ModelCallLimitMiddleware(run_limit=MODEL_CALLS),
        chosen_model,
        NoSubagents(),
    ],
    context_schema=Context,
    # The deployment serves this one as a graph of its own, whether it's declared or not. The agent
    # can't start it, and declaring it gives it the same limit and
    # choice of model if someone else does.
    subagents=[
        {
            **GENERAL_PURPOSE_SUBAGENT,
            "name": "general-purpose",
            "middleware": [ModelCallLimitMiddleware(run_limit=MODEL_CALLS), chosen_model],
            "async": True,
        }
    ],
)
