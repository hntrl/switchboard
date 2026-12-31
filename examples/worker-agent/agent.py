"""The agent: a model, a log, its own traces, and GitHub to read."""

from deepagents.middleware.subagents import GENERAL_PURPOSE_SUBAGENT
from langchain.agents.middleware import ModelCallLimitMiddleware
from managed_deepagents import define_deep_agent

from middleware import NoSubagents, chosen_model, sql_guide
from models import DEFAULT_MODEL
from tools.github import open_pull_request, read_github
from tools.issues import report_issue
from tools.switchboard import Context, run_statement
from tools.traces import read_traces

MODEL_CALLS = 100
"""How often a run calls the model before it's ended."""

agent = define_deep_agent(
    name="worker-agent",
    model=DEFAULT_MODEL,
    tools=[run_statement, read_traces, read_github, open_pull_request, report_issue],
    middleware=[
        ModelCallLimitMiddleware(run_limit=MODEL_CALLS),
        chosen_model,
        sql_guide,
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
