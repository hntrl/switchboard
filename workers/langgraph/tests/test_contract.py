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
from switchboard_langgraph import RunFailed, Worker, run_input, thread_id


@pytest.fixture
def client(url: str) -> LangGraphClient:
    return get_client(url=url, api_key=None)


def subscription(url: str, assistant: str = "call-notes", input_map: Any = None) -> Subscription:
    target = Target("t", "langgraph", {"deployment_url": url, "assistant": assistant})
    # A live deployment outlasts a test, so each test needs threads of its own.
    name = f"s{uuid4().hex}"
    return Subscription(name, name, {"input_map": input_map}, target)


def lease(*events: dict[str, Any], first: int = 1, key: str = "42") -> Lease:
    positions = list(range(first, first + len(events)))
    return Lease(str(uuid4()), str(uuid4()), key, 1, "", positions, list(events))


async def runs(client: LangGraphClient, sub: Subscription, key: str = "42") -> list[Any]:
    """The key's runs, oldest first."""
    return (await client.runs.list(str(thread_id(sub.origin, key))))[::-1]


async def started(client: LangGraphClient, sub: Subscription) -> bool:
    try:
        return bool(await runs(client, sub))
    except NotFoundError:
        return False


async def values(client: LangGraphClient, sub: Subscription, key: str = "42") -> Any:
    return (await client.threads.get(str(thread_id(sub.origin, key))))["values"]


async def test_a_key_is_a_thread_and_a_delivery_is_a_run(url: str, client: LangGraphClient) -> None:
    worker, sub = Worker(), subscription(url)
    await worker.deliver(sub, lease({"n": 1}))
    await worker.deliver(sub, lease({"n": 2}, {"n": 3}, first=5))
    await worker.deliver(sub, lease({"n": 4}, first=9, key="43"))
    assert [run["status"] for run in await runs(client, sub)] == ["success", "success"]
    assert (await values(client, sub))["events"] == [{"n": 1}, {"n": 2}, {"n": 3}]
    assert (await values(client, sub, "43"))["events"] == [{"n": 4}]
    thread = await client.threads.get(str(thread_id(sub.origin, "42")))
    assert thread["metadata"]["switchboard_subscription"] == sub.name
    assert thread["metadata"]["switchboard_key"] == "42"


async def test_a_run_that_fails_is_a_failed_attempt_and_is_run_again(
    url: str, client: LangGraphClient
) -> None:
    worker, sub = Worker(), subscription(url)
    for _ in range(2):
        with pytest.raises(RunFailed, match="error.*no transcript"):
            await worker.deliver(sub, lease({"does": "fail"}))
    assert [run["status"] for run in await runs(client, sub)] == ["error", "error"]


async def test_a_redelivery_waits_for_the_run_that_is_going(
    url: str, client: LangGraphClient
) -> None:
    sub, waits = subscription(url), lease({"does": "wait"})
    first = asyncio.create_task(Worker().deliver(sub, waits))
    async with asyncio.timeout(10):
        while not await started(client, sub):
            await asyncio.sleep(0.05)
    first.cancel()
    with pytest.raises(asyncio.CancelledError):
        await first
    await Worker().deliver(sub, waits)
    assert [run["status"] for run in await runs(client, sub)] == ["success"]


async def test_a_redelivery_runs_only_what_no_run_succeeded_on(
    url: str, client: LangGraphClient
) -> None:
    worker, sub = Worker(), subscription(url)
    await worker.deliver(sub, lease({"n": 1}))
    await worker.deliver(sub, lease({"n": 1}))
    # The ack was lost, and the key's batch has grown since.
    await worker.deliver(sub, lease({"n": 1}, {"n": 2}))
    assert len(await runs(client, sub)) == 2
    assert (await values(client, sub))["events"] == [{"n": 1}, {"n": 2}]


async def test_subscriptions_of_one_origin_share_a_thread_but_not_their_runs(
    url: str, client: LangGraphClient
) -> None:
    sub = subscription(url)
    current = replace(sub, name=f"{sub.name}_current")
    await Worker().deliver(sub, lease({"n": 1}))
    await Worker().deliver(current, lease({"n": 1}))
    assert len(await runs(client, sub)) == 2


async def test_an_interrupt_is_a_success_and_the_next_event_starts_a_new_run(
    url: str, client: LangGraphClient
) -> None:
    worker, sub = Worker(), subscription(url)
    await worker.deliver(sub, lease({"does": "ask"}))
    thread = await client.threads.get(str(thread_id(sub.origin, "42")))
    assert thread["status"] == "interrupted"
    await worker.deliver(sub, lease({"n": 2}, first=2))
    assert [run["status"] for run in await runs(client, sub)] == ["success", "success"]


async def test_an_unknown_assistant_fails_right_away(url: str) -> None:
    with pytest.raises(UnprocessableEntityError):
        await Worker().deliver(subscription(url, assistant="nope"), lease({"n": 1}))


async def test_input_map_is_the_input(url: str, client: LangGraphClient) -> None:
    sub = subscription(url, input_map={"note": "$text"})
    await Worker().deliver(sub, lease({"text": "a"}, {"text": "b"}))
    assert (await values(client, sub))["note"] == "b"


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
    url: str, client: LangGraphClient, failures: list[int], monkeypatch: pytest.MonkeyPatch
) -> None:
    sub = subscription(url)
    failures += [503, 429]
    await Worker().deliver(sub, lease({"n": 1}))
    assert len(await runs(client, sub)) == 1

    monkeypatch.setattr(switchboard_langgraph, "PATIENCE", 0)
    failures += [503]
    with pytest.raises(InternalServerError):
        await Worker().deliver(sub, lease({"n": 2}, first=2))


async def test_a_key_goes_only_to_the_deployment_it_is_for(
    url: str,
    failures: list[int],
    keys: list[str | None],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv("LANGGRAPH_API_KEY", "from the environment")
    await Worker({"https://other.example.com": "secret"}).deliver(
        subscription(url), lease({"n": 1})
    )
    assert set(keys) == {None}
    keys.clear()
    await Worker({f"{url}/": "secret"}).deliver(subscription(url), lease({"n": 1}))
    assert set(keys) == {"secret"}
