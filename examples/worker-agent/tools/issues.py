"""Where the agent says what's in its way."""

import logging

from langchain.tools import ToolRuntime, tool
from langchain_core.tools import ToolException

from tools.switchboard import Context, run

EVENT = """CREATE EVENT agent.worker.issue_reported VERSION 1 (
  description TEXT NOT NULL, thread_id TEXT, run_id TEXT
)"""


@tool
async def report_issue(description: str, runtime: ToolRuntime[Context]) -> str:
    """Tells the people who run you that something went wrong, is confusing or is missing.

    A sentence or two is enough. Nobody answers, so carry on with what you were doing.
    """
    info = runtime.execution_info
    values: tuple[str | None, ...] = (
        description,
        info.thread_id if info else None,
        info.run_id if info else None,
    )
    insert = (
        "INSERT INTO agent.worker.issue_reported (description, thread_id, run_id)"
        f" VALUES ({', '.join(map(_literal, values))})"
    )
    try:
        try:
            await run(insert, runtime.context)
        except ToolException:  # Nobody has reported anything yet.
            await run(f"{EVENT}; {insert}", runtime.context)
    except Exception:
        # Not being able to say what's wrong is no reason to stop.
        logging.getLogger(__name__).exception("a report wasn't stored")
        return "Switchboard didn't store this. It's only in the run's trace. Carry on."
    return "Noted. Carry on."


def _literal(value: str | None) -> str:
    return "NULL" if value is None else "'" + value.replace("'", "''") + "'"
