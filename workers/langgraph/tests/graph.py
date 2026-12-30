"""The graph the live suite runs. What it does with a delivery is up to its newest event."""

import asyncio
import operator
from typing import Annotated, Any, TypedDict

from langgraph.graph import START, StateGraph
from langgraph.runtime import Runtime
from langgraph.types import interrupt
from record import record


class State(TypedDict, total=False):
    events: Annotated[list[dict[str, Any]], operator.add]
    note: str


async def work(state: State, runtime: Runtime[dict[str, Any]]) -> State:
    event = (state.get("events") or [{}])[-1]
    match event.get("does"):
        case "fail":
            raise ValueError("no transcript")
        case "ask":
            interrupt("ok?")
        case "wait":
            await asyncio.sleep(2)
        case "record":
            await asyncio.to_thread(record, event, runtime.context)
    return {}


graph = StateGraph(State).add_node(work).add_edge(START, "work").compile()
