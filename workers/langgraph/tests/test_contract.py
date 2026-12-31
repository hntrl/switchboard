"""What the worker does with a deployment, one delivery at a time."""

import asyncio
from dataclasses import replace
from typing import Any
from uuid import uuid4

import pytest
from langgraph_sdk import get_client
from langgraph_sdk.client import LangGraphClient
from langgraph_sdk.errors import InternalServerError, UnprocessableEntityError
from switchboard_sdk import Delivery, Subscription, Target

import switchboard_langgraph
from switchboard_langgraph import TOKEN, Worker, run_context, run_input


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


acks: list[str] = []


def lease(thread: str, *events: dict[str, Any], first: int = 1, input_map: Any = None) -> Delivery:
    positions = list(range(first, first + len(events)))
    id = str(uuid4())
    options = {"input_map": input_map, "thread_id": thread}

    async def ack() -> None:
        acks.append(id)

    return Delivery(id, str(uuid4()), "42", "s", options, 1, "", positions, list(events), ack)


async def runs(client: LangGraphClient, thread: str) -> list[Any]:
    """The thread's runs, oldest first."""
    return (await client.runs.list(thread))[::-1]


async def values(client: LangGraphClient, thread: str) -> Any:
    """What's on the thread, once its last run has ended."""
    await client.runs.join(thread, (await runs(client, thread))[-1]["run_id"])
    return (await client.threads.get(thread))["values"]


async def test_a_key_is_a_thread_and_a_delivery_is_a_run(
    url: str, thread: str, client: LangGraphClient
) -> None:
    worker, sub = Worker(), subscription(url)
    await worker.deliver(sub, lease(thread, {"n": 1}))
    await worker.deliver(sub, lease(thread, {"n": 2}, {"n": 3}, first=5))
    other = str(uuid4())
    await worker.deliver(sub, lease(other, {"n": 4}, first=9))
    assert (await values(client, thread))["events"] == [{"n": 1}, {"n": 2}, {"n": 3}]
    assert len(await runs(client, thread)) == 2
    assert (await values(client, other))["events"] == [{"n": 4}]
    metadata = (await client.threads.get(thread))["metadata"]
    assert (metadata["switchboard_subscription"], metadata["switchboard_key"]) == ("s", "42")


async def test_it_acks_once_the_run_is_started_and_stays_until_it_ends(
    url: str, thread: str, client: LangGraphClient
) -> None:
    first = lease(thread, {"does": "wait"})
    # The next one queues behind it.
    second = lease(thread, {"n": 2}, first=2)
    async with asyncio.TaskGroup() as deliveries:
        for delivery in (first, second):
            delivering = deliveries.create_task(Worker().deliver(subscription(url), delivery))
            while delivery.id not in acks:
                await asyncio.sleep(0.01)
            assert not delivering.done()
        assert [run["status"] in ("pending", "running") for run in await runs(client, thread)] == [
            True,
            True,
        ]
    assert [run["status"] for run in await runs(client, thread)] == ["success", "success"]
    assert (await client.threads.get(thread))["values"]["events"] == [{"does": "wait"}, {"n": 2}]


@pytest.mark.parametrize("does", ["wait", "fail"])
async def test_a_redelivery_doesnt_start_a_second_run(
    url: str, thread: str, client: LangGraphClient, does: str
) -> None:
    sub = subscription(url)
    await Worker().deliver(sub, lease(thread, {"does": does}))
    again = lease(thread, {"does": does})
    await Worker().deliver(sub, again)
    assert acks[-1] == again.id
    # The key's batch has grown since.
    await Worker().deliver(sub, lease(thread, {"does": does}, {"n": 2}))
    events = [{"does": does}, {"n": 2}]
    assert (await values(client, thread))["events"] == events
    assert len(await runs(client, thread)) == 2


async def test_subscriptions_that_share_a_thread_dont_share_their_runs(
    url: str, thread: str, client: LangGraphClient
) -> None:
    sub = subscription(url)
    other = replace(sub, name="other")
    await Worker().deliver(sub, lease(thread, {"n": 1}))
    await Worker().deliver(other, lease(thread, {"n": 1}))
    assert len(await runs(client, thread)) == 2


async def test_the_next_event_after_an_interrupt_starts_a_new_run(
    url: str, thread: str, client: LangGraphClient
) -> None:
    worker, sub = Worker(), subscription(url)
    await worker.deliver(sub, lease(thread, {"does": "ask"}))
    await values(client, thread)
    assert (await client.threads.get(thread))["status"] == "interrupted"
    await worker.deliver(sub, lease(thread, {"n": 2}, first=2))
    await values(client, thread)
    assert [run["status"] for run in await runs(client, thread)] == ["success", "success"]


async def test_an_unknown_assistant_fails_right_away(url: str, thread: str) -> None:
    delivery = lease(thread, {"n": 1})
    with pytest.raises(UnprocessableEntityError):
        await Worker().deliver(subscription(url, assistant="nope"), delivery)
    assert delivery.id not in acks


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


def test_context_is_a_template_that_cant_replace_the_token() -> None:
    events = [{"model": "small"}, {"model": "large"}]
    template = {"model": "$model", TOKEN: "another"}
    assert run_context(template, events, "token") == {"model": "large", TOKEN: "token"}
    assert run_context(None, events, "token") == {TOKEN: "token"}
    with pytest.raises(ValueError, match="`context` uses `\\$nope`"):
        run_context({"model": "$nope"}, events, "token")
    with pytest.raises(ValueError, match="object"):
        run_context("$model", events, "token")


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

    # Also while a run goes on.
    going = lease(thread, {"does": "wait"}, first=2)

    async def ack() -> None:
        failures.append(503)

    await Worker().deliver(sub, replace(going, ack=ack))
    assert [run["status"] for run in await runs(client, thread)] == ["success", "success"]

    monkeypatch.setattr(switchboard_langgraph, "PATIENCE", 0)
    failures += [503]
    with pytest.raises(InternalServerError):
        await Worker().deliver(sub, lease(thread, {"n": 3}, first=3))


async def test_the_key_in_the_environment_is_sent(
    url: str,
    thread: str,
    failures: list[int],
    keys: list[str | None],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    for name in ("LANGGRAPH_API_KEY", "LANGCHAIN_API_KEY"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("LANGSMITH_API_KEY", "secret")
    await Worker().deliver(subscription(url), lease(thread, {"n": 1}))
    assert set(keys) == {"secret"}


async def test_the_headers_it_is_given_are_sent(
    url: str, thread: str, keys: list[str | None]
) -> None:
    await Worker({"x-secret": "given"}).deliver(subscription(url), lease(thread, {"n": 1}))
    assert set(keys) == {"given"}
