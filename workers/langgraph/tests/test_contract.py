"""What the worker does with a deployment, one delivery at a time."""

import asyncio
from dataclasses import replace
from typing import Any
from uuid import uuid4

import pytest
from langgraph_sdk import get_client
from langgraph_sdk.client import LangGraphClient
from langgraph_sdk.errors import InternalServerError, NotFoundError, UnprocessableEntityError
from switchboard_sdk import Lease, Subscription, Target

import switchboard_langgraph
from switchboard_langgraph import RunFailed, Worker, run_input


@pytest.fixture
def client(url: str) -> LangGraphClient:
    return get_client(url=url, api_key=None)


def subscription(url: str, assistant: str = "call-notes") -> Subscription:
    target = Target("t", "langgraph", {"deployment_url": url, "assistant": assistant})
    return Subscription("s", target)


@pytest.fixture
def thread() -> str:
    """A live deployment outlasts a test, so each test needs a thread of its own."""
    return str(uuid4())


def lease(thread: str, *events: dict[str, Any], first: int = 1, input_map: Any = None) -> Lease:
    positions = list(range(first, first + len(events)))
    options = {"input_map": input_map, "thread_id": thread}
    return Lease(str(uuid4()), str(uuid4()), "42", "s", options, 1, "", positions, list(events))


async def runs(client: LangGraphClient, thread: str) -> list[Any]:
    """The thread's runs, oldest first."""
    return (await client.runs.list(thread))[::-1]


async def started(client: LangGraphClient, thread: str) -> bool:
    try:
        return bool(await runs(client, thread))
    except NotFoundError:
        return False


async def values(client: LangGraphClient, thread: str) -> Any:
    return (await client.threads.get(thread))["values"]


async def test_a_key_is_a_thread_and_a_delivery_is_a_run(
    url: str, thread: str, client: LangGraphClient
) -> None:
    worker, sub = Worker(), subscription(url)
    await worker.deliver(sub, lease(thread, {"n": 1}))
    await worker.deliver(sub, lease(thread, {"n": 2}, {"n": 3}, first=5))
    other = str(uuid4())
    await worker.deliver(sub, lease(other, {"n": 4}, first=9))
    assert [run["status"] for run in await runs(client, thread)] == ["success", "success"]
    assert (await values(client, thread))["events"] == [{"n": 1}, {"n": 2}, {"n": 3}]
    assert (await values(client, other))["events"] == [{"n": 4}]
    metadata = (await client.threads.get(thread))["metadata"]
    assert (metadata["switchboard_subscription"], metadata["switchboard_key"]) == ("s", "42")


async def test_a_run_that_fails_is_a_failed_attempt_and_is_run_again(
    url: str, thread: str, client: LangGraphClient
) -> None:
    worker, sub = Worker(), subscription(url)
    for _ in range(2):
        with pytest.raises(RunFailed, match="error.*no transcript"):
            await worker.deliver(sub, lease(thread, {"does": "fail"}))
    assert [run["status"] for run in await runs(client, thread)] == ["error", "error"]


async def test_a_redelivery_waits_for_the_run_that_is_going(
    url: str, thread: str, client: LangGraphClient
) -> None:
    sub, waits = subscription(url), lease(thread, {"does": "wait"})
    first = asyncio.create_task(Worker().deliver(sub, waits))
    async with asyncio.timeout(10):
        while not await started(client, thread):
            await asyncio.sleep(0.05)
    first.cancel()
    with pytest.raises(asyncio.CancelledError):
        await first
    await Worker().deliver(sub, waits)
    assert [run["status"] for run in await runs(client, thread)] == ["success"]


async def test_a_redelivery_runs_only_what_no_run_succeeded_on(
    url: str, thread: str, client: LangGraphClient
) -> None:
    worker, sub = Worker(), subscription(url)
    await worker.deliver(sub, lease(thread, {"n": 1}))
    await worker.deliver(sub, lease(thread, {"n": 1}))
    # The ack was lost, and the key's batch has grown since.
    await worker.deliver(sub, lease(thread, {"n": 1}, {"n": 2}))
    assert len(await runs(client, thread)) == 2
    assert (await values(client, thread))["events"] == [{"n": 1}, {"n": 2}]


async def test_subscriptions_that_share_a_thread_dont_share_their_runs(
    url: str, thread: str, client: LangGraphClient
) -> None:
    sub = subscription(url)
    other = replace(sub, name="other")
    await Worker().deliver(sub, lease(thread, {"n": 1}))
    await Worker().deliver(other, lease(thread, {"n": 1}))
    assert len(await runs(client, thread)) == 2


async def test_an_interrupt_is_a_success_and_the_next_event_starts_a_new_run(
    url: str, thread: str, client: LangGraphClient
) -> None:
    worker, sub = Worker(), subscription(url)
    await worker.deliver(sub, lease(thread, {"does": "ask"}))
    assert (await client.threads.get(thread))["status"] == "interrupted"
    await worker.deliver(sub, lease(thread, {"n": 2}, first=2))
    assert [run["status"] for run in await runs(client, thread)] == ["success", "success"]


async def test_an_unknown_assistant_fails_right_away(url: str, thread: str) -> None:
    with pytest.raises(UnprocessableEntityError):
        await Worker().deliver(subscription(url, assistant="nope"), lease(thread, {"n": 1}))


async def test_input_map_is_the_input(url: str, thread: str, client: LangGraphClient) -> None:
    about = lease(thread, {"text": "a"}, {"text": "b"}, input_map={"note": "$text"})
    await Worker().deliver(subscription(url), about)
    assert (await values(client, thread))["note"] == "b"


def test_input_map_is_a_template() -> None:
    events = [{"text": "a", "n": 1}, {"text": "b", "n": 2}]
    template = {"messages": [{"role": "user", "content": "$text"}], "all": "$*", "k": 3}
    assert run_input(template, events) == {
        "messages": [{"role": "user", "content": "b"}],
        "all": events,
        "k": 3,
    }
    assert run_input(None, events) == {"events": events}
    with pytest.raises(ValueError, match="nope"):
        run_input({"x": "$nope"}, events)


async def test_an_outage_is_waited_out(
    url: str,
    thread: str,
    client: LangGraphClient,
    failures: list[int],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    sub = subscription(url)
    failures += [503, 429]
    await Worker().deliver(sub, lease(thread, {"n": 1}))
    assert len(await runs(client, thread)) == 1

    monkeypatch.setattr(switchboard_langgraph, "PATIENCE", 0)
    failures += [503]
    with pytest.raises(InternalServerError):
        await Worker().deliver(sub, lease(thread, {"n": 2}, first=2))


async def test_a_key_goes_only_to_the_deployment_it_is_for(
    url: str,
    thread: str,
    failures: list[int],
    keys: list[str | None],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("LANGGRAPH_API_KEY", "from the environment")
    await Worker({"https://other.example.com": "secret"}).deliver(
        subscription(url), lease(thread, {"n": 1})
    )
    assert set(keys) == {None}
    keys.clear()
    await Worker({f"{url}/": "secret"}).deliver(subscription(url), lease(thread, {"n": 1}))
    assert set(keys) == {"secret"}
