"""Where the agent says what's in its way."""

from langchain.tools import tool


@tool
def report_issue(description: str) -> str:
    """Tells the people who run you that something went wrong, is confusing or is missing.

    A sentence or two is enough. Nobody answers, so carry on with what you were doing.
    """
    # The call is in the run's trace, and that's where it's read.
    return "Noted. Carry on."
