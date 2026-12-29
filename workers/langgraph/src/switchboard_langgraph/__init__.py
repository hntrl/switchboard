"""Runs LangGraph assistants on Switchboard events: a thread per key, and a run per delivery."""

import asyncio
import logging
from collections.abc import Mapping
from typing import Any
from uuid import NAMESPACE_URL, UUID, uuid5

import httpx
from langgraph_sdk import get_client
from langgraph_sdk.client import LangGraphClient
from switchboard_sdk import Lease, Subscription

logger = logging.getLogger("switchboard_langgraph")

TARGET_TYPE = """
CREATE TARGET TYPE IF NOT EXISTS langgraph VERSION 1
  TARGET OPTIONS (deployment_url TEXT NOT NULL, assistant TEXT NOT NULL)
  SUBSCRIPTION OPTIONS (input_map JSONB)
"""

POSITIONS = "switchboard_positions"
"""The run metadata that says which events a run was given."""

PATIENCE = 300.0
"""How long a deployment may be unreachable before that's a failed attempt, in seconds."""


class RunFailed(Exception):
    """A run ended in anything but success."""


def thread_id(subscription: str, key: str) -> UUID:
    """The key's thread. Derived, so nothing has to be stored."""
    return uuid5(uuid5(NAMESPACE_URL, f"switchboard:{subscription}"), key)


def run_input(input_map: Any, events: list[dict[str, Any]]) -> Any:
    """The graph's input. `input_map` is a template of it: `"$*"` stands for all of the events,
    and `"$name"` for a column of the newest one. Without one, the input is `{"events": …}`."""
    if input_map is None:
        return {"events": events}

    def fill(value: Any) -> Any:
        if isinstance(value, dict):
            return {name: fill(inner) for name, inner in value.items()}
        if isinstance(value, list):
            return [fill(inner) for inner in value]
        if value == "$*":
            return events
        if isinstance(value, str) and value.startswith("$"):
            if value[1:] not in events[-1]:
                raise ValueError(f"`input_map` uses `{value}`, but the event has no such column")
            return events[-1][value[1:]]
        return value

    return fill(input_map)


class Worker:
    """Delivers leases to deployments.

    `api_keys` holds each deployment's key by its URL. A target can name any URL, so a key only
    ever goes to the one it was configured for.
    """

    def __init__(self, api_keys: Mapping[str, str] | None = None) -> None:
        self._api_keys = {url.rstrip("/"): key for url, key in (api_keys or {}).items()}
        self._clients: dict[str, LangGraphClient] = {}

    async def deliver(self, subscription: Subscription, lease: Lease) -> None:
        """Runs the assistant on the lease's events, and returns once the run has succeeded."""
        clock = asyncio.get_running_loop()
        pause, give_up = 1.0, clock.time() + PATIENCE
        while True:
            try:
                return await self._run(subscription, lease)
            except httpx.HTTPError as error:
                # An outage says nothing about the event, so it shouldn't use up the attempts.
                if not _is_outage(error) or clock.time() + pause > give_up:
                    raise
                logger.warning("%s: %r", subscription.target.name, error)
            await asyncio.sleep(pause)
            pause = min(pause * 2, 30)

    async def _run(self, subscription: Subscription, lease: Lease) -> None:
        client = self._client(subscription.target.options["deployment_url"])
        thread = str(thread_id(subscription.origin, lease.key))
        about = {"switchboard_subscription": subscription.name, "switchboard_key": lease.key}
        await client.threads.create(thread_id=thread, if_exists="do_nothing", metadata=about)

        # A worker that died may have started a run already. Wait for that one, not a second.
        done: set[int] = set()
        runs = await client.runs.list(thread, limit=20, select=["run_id", "status", "metadata"])
        for run in runs:
            metadata = run["metadata"] or {}
            given = set(metadata.get(POSITIONS, ()))
            # Another subscription can share the thread, and be given the same events.
            is_ours = metadata.get("switchboard_subscription") == subscription.name
            if not is_ours or given.isdisjoint(lease.positions):
                continue
            if run["status"] in ("pending", "running"):
                await self._finish(client, thread, run["run_id"])
                done |= given
            elif run["status"] == "success":
                done |= given

        left = [
            (position, event)
            for position, event in zip(lease.positions, lease.events, strict=True)
            if position not in done
        ]
        if not left:
            return
        run = await client.runs.create(
            thread,
            subscription.target.options["assistant"],
            input=run_input(subscription.options["input_map"], [event for _, event in left]),
            metadata={**about, POSITIONS: [position for position, _ in left]},
            multitask_strategy="enqueue",
        )
        await self._finish(client, thread, run["run_id"])

    async def _finish(self, client: LangGraphClient, thread: str, run: str) -> None:
        """Waits for a run to succeed."""
        while True:
            await client.runs.join(thread, run)
            status: str = (await client.runs.get(thread, run))["status"]
            if status == "success":
                return
            if status not in ("pending", "running"):
                problem = (await client.threads.get(thread)).get("error")
                raise RunFailed(f"run {run} on thread {thread}: {status}, {problem}")

    def _client(self, url: str) -> LangGraphClient:
        url = url.rstrip("/")
        if url not in self._clients:
            # Passing None keeps the SDK from sending the key it finds in the environment.
            self._clients[url] = get_client(url=url, api_key=self._api_keys.get(url))
        return self._clients[url]


def _is_outage(error: httpx.HTTPError) -> bool:
    response = getattr(error, "response", None)
    return response is None or response.status_code == 429 or response.status_code >= 500
