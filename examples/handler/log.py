"""How runs that Switchboard started say how they ended, in its log."""

import os

from fastmcp import Client

from state import Run


async def run_sql(sql: str) -> list[dict[str, object]]:
    """Runs a statement through proxy.py, and gives the rows it has."""
    url = os.environ["SWITCHBOARD_URL"].rstrip("/") + "/mcp"
    async with Client(url, auth=os.environ["SWITCHBOARD_TOKEN"], timeout=30) as switchboard:
        answer = await switchboard.call_tool("run_statement", {"sql": sql})
    content = answer.structured_content or {}
    rows: list[dict[str, object]] = content["results"][-1].get("rows", [])
    return rows


async def record_end(run: Run, run_id: str, *, text: str = "", error: str | None = None) -> None:
    """Inserts how a run ended. The first word on a run is the one that counts: its id is the
    event's, so inserting another changes nothing."""
    if not run["event"]:
        return
    values = (f"ended-{run_id}", run["thread"], run["reply_to"], text, error)
    await run_sql(
        f"INSERT INTO thread.run_ended IN RESPONSE TO ({quoted(run['event'])})"
        f" (_id, thread, reply_to, text, error) VALUES ({', '.join(map(quoted, values))})"
    )


async def error_of(run_id: str) -> str | None:
    """The error that a run ended with, if it's in the log."""
    ended = await run_sql(
        f"SELECT error FROM thread.run_ended WHERE _id = {quoted(f'ended-{run_id}')}"
    )
    return str(ended[0]["error"]) if ended and ended[0]["error"] else None


def quoted(value: str | None) -> str:
    return "NULL" if value is None else "'" + value.replace("'", "''") + "'"
