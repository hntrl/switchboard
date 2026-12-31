"""Runs LangGraph assistants on Switchboard events: a thread per key, and a run per delivery."""

import asyncio
import logging
from collections.abc import Awaitable, Callable, Mapping
from functools import partial
from typing import Any, TypeVar

import httpx
from langgraph_sdk import get_client
from langgraph_sdk.client import LangGraphClient
from switchboard_sdk import Delivery, Lease, Subscription, thread_id

logger = logging.getLogger("switchboard_langgraph")

T = TypeVar("T")

TARGET_TYPE = """
CREATE TARGET TYPE IF NOT EXISTS langgraph VERSION 2
  TARGET OPTIONS (deployment_url TEXT NOT NULL, assistant TEXT NOT NULL)
  SUBSCRIPTION OPTIONS (input_map JSONB, context JSONB, thread_id TEXT)
"""

POSITIONS = "switchboard_positions"
"""The run metadata that says which events a run was given."""

TOKEN = "__switchboard_token__"
"""Where a run's context has its token. LangGraph copies the context to checkpoints and traces, but
leaves out what starts with `__`. A name that ends with it too can be a field of a Python class."""

PATIENCE = 300.0
"""How long a deployment may be unreachable before that's a failed attempt, in seconds."""


def run_input(input_map: Any, events: list[dict[str, Any]]) -> Any:
    """The graph's input: `input_map` filled in, or `{"events": …}` without one."""
    return {"events": events} if input_map is None else _filled("input_map", input_map, events)


def run_context(context: Any, events: list[dict[str, Any]], token: str) -> dict[str, Any]:
    """The run's context: the option `context` filled in, and the token, which it can't replace."""
    filled = {} if context is None else _filled("context", context, events)
    if not isinstance(filled, dict):
        raise ValueError("`context` has to be a JSON object")
    return {**filled, TOKEN: token}


def _filled(option: str, template: Any, events: list[dict[str, Any]]) -> Any:
    """`"$*"` stands for all of the events, and `"$name"` for a column of the newest one."""
    if isinstance(template, dict):
        return {name: _filled(option, inner, events) for name, inner in template.items()}
    if isinstance(template, list):
        return [_filled(option, inner, events) for inner in template]
    if template == "$*":
        return events
    if isinstance(template, str) and template.startswith("$"):
        if template[1:] not in events[-1]:
            raise ValueError(f"`{option}` uses `{template}`, but the event has no such column")
        return events[-1][template[1:]]
    return template


class Worker:
    """Delivers leases to deployments. Each is sent `headers`, and the environment's API key."""

    def __init__(self, headers: Mapping[str, str] | None = None) -> None:
        self._headers = headers
        self._clients: dict[str, LangGraphClient] = {}

    async def deliver(self, subscription: Subscription, lease: Delivery) -> None:
        """Starts a run on the lease's events, acks once the deployment has it, and stays until it
        ends, because the token it was given ends with the delivery."""
        name = subscription.target.name
        client = self._client(subscription.target.options["deployment_url"])
        thread = thread_id(lease)
        runs = await _insist(name, partial(self._start, client, thread, subscription, lease))
        await lease.ack()
        for id in runs:
            pause = 1.0
            while await _insist(name, partial(_is_going, client, thread, id)):
                await asyncio.sleep(pause)
                pause = min(pause * 2, 10)

    async def _start(
        self, client: LangGraphClient, thread: str, subscription: Subscription, lease: Lease
    ) -> list[str]:
        """Starts what isn't started yet, and gives the ids of the runs that have the events."""
        about = {"switchboard_subscription": subscription.name, "switchboard_key": lease.key}
        await client.threads.create(thread_id=thread, if_exists="do_nothing", metadata=about)

        # A worker that died before its ack may have started a run already.
        started: set[int] = set()
        ids: list[str] = []
        runs = await client.runs.list(thread, limit=20, select=["run_id", "metadata"])
        for run in runs:
            metadata = run["metadata"] or {}
            # Another subscription can share the thread, and be given the same events.
            if metadata.get("switchboard_subscription") != subscription.name:
                continue
            given = set(metadata.get(POSITIONS, ())).intersection(lease.positions)
            if given:
                started |= given
                ids.append(run["run_id"])

        left = [
            (position, event)
            for position, event in zip(lease.positions, lease.events, strict=True)
            if position not in started
        ]
        if not left:
            return ids
        events = [event for _, event in left]
        run = await client.runs.create(
            thread,
            subscription.target.options["assistant"],
            input=run_input(lease.options["input_map"], events),
            metadata={**about, POSITIONS: [position for position, _ in left]},
            context=run_context(lease.options.get("context"), events, lease.token),
            multitask_strategy="enqueue",
        )
        return [*ids, run["run_id"]]

    def _client(self, url: str) -> LangGraphClient:
        if url not in self._clients:
            self._clients[url] = get_client(url=url, headers=self._headers)
        return self._clients[url]


async def _insist(name: str, call: Callable[[], Awaitable[T]]) -> T:
    """Calls a deployment until it answers. An outage says nothing about the event, so it shouldn't
    use up the attempts."""
    clock = asyncio.get_running_loop()
    pause, give_up = 1.0, clock.time() + PATIENCE
    while True:
        try:
            return await call()
        except httpx.HTTPError as error:
            if not _is_outage(error) or clock.time() + pause > give_up:
                raise
            logger.warning("%s: %r", name, error)
        await asyncio.sleep(pause)
        pause = min(pause * 2, 30)


async def _is_going(client: LangGraphClient, thread: str, run: str) -> bool:
    return (await client.runs.get(thread, run))["status"] in ("pending", "running")


def _is_outage(error: httpx.HTTPError) -> bool:
    response = getattr(error, "response", None)
    return response is None or response.status_code == 429 or response.status_code >= 500
