"""The graph the live suite runs. What it does with a delivery is up to its newest event."""

import asyncio
import operator
from typing import Annotated, Any, TypedDict

from langgraph.graph import START, StateGraph
from langgraph.types import interrupt


class State(TypedDict, total=False):
    events: Annotated[list[dict[str, Any]], operator.add]
    note: str


async def work(state: State) -> State:
    match (state.get("events") or [{}])[-1].get("does"):
        case "fail":
            raise ValueError("no transcript")
        case "ask":
            interrupt("ok?")
        case "wait":
            await asyncio.sleep(2)
    return {}


graph = StateGraph(State).add_node(work).add_edge(START, "work").compile()
