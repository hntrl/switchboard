"""What graph.py writes to the log when an event asks it to. deployment.py does the same."""

from typing import Any

import httpx


def record(event: dict[str, Any], context: dict[str, Any]) -> None:
    """Calls `run_statement` with the token in the run's context, as a graph's MCP client would."""
    params = {"name": "run_statement", "arguments": {"sql": event["sql"]}}
    answer = httpx.post(
        event["layer"],
        json={"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params},
        headers={
            "Accept": "application/json, text/event-stream",
            "Switchboard-Token": context["__switchboard_token__"],
        },
    ).json()
    assert not answer["result"]["isError"], answer
