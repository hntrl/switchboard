import asyncio
from collections.abc import AsyncIterator, Awaitable, Callable
from contextlib import asynccontextmanager
from typing import Any

import httpx
import pytest

from switchboard_sdk import (
    Delivery,
    Lease,
    LeaseEnded,
    StatementFailed,
    Subscription,
    Switchboard,
    serve,
    thread_id,
)

SETUP = """
CREATE EVENT job.queued VERSION 1 (k TEXT, n INT);
CREATE TARGET TYPE shell VERSION 1
  TARGET OPTIONS (path TEXT NOT NULL) SUBSCRIPTION OPTIONS (command TEXT);
CREATE TARGET box TYPE shell OPTIONS (path = '/a');
CREATE TARGET other TYPE shell OPTIONS (path = '/b');
"""


def subscribe(name: str, target: str = "box", clauses: str = "") -> str:
    return (
        f"CREATE SUBSCRIPTION {name} AS SELECT k, n FROM job.queued PARTITION BY k "
        f"MAX ATTEMPTS 2 RETRY AFTER 0 SECONDS DELIVER TO {target} {clauses}"
    )


async def until(true: Callable[[], Awaitable[Any]]) -> Any:
    async with asyncio.timeout(20):
        while not (value := await true()):
            await asyncio.sleep(0.05)
        return value


@asynccontextmanager
async def serving(layer: Switchboard, *args: Any, **options: Any) -> AsyncIterator[None]:
    running = asyncio.create_task(serve(layer, *args, type="shell", **options))
    try:
        yield
    finally:
        running.cancel()
        with pytest.raises(asyncio.CancelledError):
            await running


@pytest.fixture
async def layer(url: str) -> AsyncIterator[Switchboard]:
    async with Switchboard(url) as layer:
        await layer.run_statement(SETUP)
        yield layer


async def queue(layer: Switchboard, k: str, n: int) -> None:
    await layer.run_statement(f"INSERT INTO job.queued (k, n) VALUES ('{k}', {n})")


async def key(layer: Switchboard, k: str = "a") -> dict[str, Any]:
    rows = await layer.select(f"SELECT * FROM system.keys WHERE key = '{k}'")
    return rows[0] if rows else {}


async def test_it_follows_the_catalog(layer: Switchboard) -> None:
    delivered: list[Any] = []

    async def deliver(subscription: Subscription, lease: Delivery) -> None:
        about = (subscription.name, lease.options["command"])
        delivered.append((*about, subscription.target.options["path"], lease.events))
        await lease.ack()

    async def next_delivery() -> Any:
        return await until(lambda: asyncio.sleep(0, delivered and delivered.pop(0)))

    async with serving(layer, deliver, targets=["box"]):
        await layer.run_statement(subscribe("s", clauses="WITH (command = 'ls')"))
        await layer.run_statement(subscribe("elsewhere", target="other"))
        await queue(layer, "a", 1)
        assert await next_delivery() == ("s", "ls", "/a", [{"k": "a", "n": 1}])

        await layer.run_statement("ALTER TARGET box OPTIONS (path = '/c')")
        await asyncio.sleep(1.5)
        await queue(layer, "a", 2)
        assert await next_delivery() == ("s", "ls", "/c", [{"k": "a", "n": 2}])

        await layer.run_statement("DROP SUBSCRIPTION s")
        await asyncio.sleep(1.5)
        await layer.run_statement(subscribe("again"))
        await queue(layer, "a", 3)
        assert await next_delivery() == ("again", None, "/c", [{"k": "a", "n": 3}])
    assert delivered == []


async def test_a_subscription_never_gets_options_its_target_had_before_it(
    layer: Switchboard, monkeypatch: pytest.MonkeyPatch
) -> None:
    run, first, paths = layer.run_statement, [True], []

    # The catalog changes while the worker is reading it.
    async def run_statement(sql: str) -> list[dict[str, Any]]:
        results = await run(sql)
        reads = "FROM system.targets " in sql or "FROM system.subscriptions " in sql
        if reads and first:
            first.clear()
            await run("ALTER TARGET box OPTIONS (path = '/c')")
            await run(subscribe("s"))
            await queue(layer, "a", 1)
        return results

    async def deliver(subscription: Subscription, lease: Delivery) -> None:
        paths.append(subscription.target.options["path"])
        await lease.ack()

    monkeypatch.setattr(layer, "run_statement", run_statement)
    async with serving(layer, deliver):
        await until(lambda: asyncio.sleep(0, paths))
    assert paths == ["/c"]


async def test_a_raise_is_a_failed_attempt_and_parks_the_key(layer: Switchboard) -> None:
    attempts: list[int] = []

    async def deliver(_: Subscription, lease: Delivery) -> None:
        if lease.key == "a":
            attempts.append(lease.attempt)
            raise ValueError("no such file")
        await lease.ack()

    await layer.run_statement(subscribe("s"))
    async with serving(layer, deliver):
        await queue(layer, "a", 1)
        await queue(layer, "b", 1)

        async def parked() -> bool:
            return (await key(layer)).get("status") == "parked"

        async def moved_on() -> bool:
            return (await key(layer, "b")).get("lag") == 0

        await until(parked)
        await until(moved_on)
    assert attempts == [1, 2]
    [event] = await layer.select("SELECT data FROM log WHERE _event = 'system.key.parked'")
    assert "ValueError: no such file" in str(event["data"])


async def test_ending_without_an_ack_is_a_failed_attempt(layer: Switchboard) -> None:
    async def deliver(_: Subscription, __: Delivery) -> None:
        pass

    async def parked() -> bool:
        return (await key(layer)).get("status") == "parked"

    await layer.run_statement(subscribe("s"))
    async with serving(layer, deliver):
        await queue(layer, "a", 1)
        await until(parked)
    [event] = await layer.select("SELECT data FROM log WHERE _event = 'system.key.parked'")
    assert "without an ack" in str(event["data"])


async def test_the_key_goes_on_after_the_ack_and_the_run_keeps_its_token(
    layer: Switchboard,
) -> None:
    await layer.run_statement("CREATE EVENT job.done VERSION 1 (n INT)")
    await layer.run_statement(subscribe("s"))
    tokens: list[str] = []
    refused: list[bool] = []

    async def insert(token: str) -> bool:
        sql = "INSERT INTO job.done (n) VALUES (1)"
        params = {"name": "run_statement", "arguments": {"sql": sql}}
        request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}
        server = layer.mcp(token=token)
        accept = {"Accept": "application/json, text/event-stream"}
        async with httpx.AsyncClient(headers=server["headers"] | accept) as http:
            answer = (await http.post(server["url"], json=request)).json()
        return bool(answer["result"]["isError"])

    async def deliver(_: Subscription, lease: Delivery) -> None:
        tokens.append(lease.token)
        await lease.ack()
        if lease.events[0]["n"] != 1:
            return
        await until(lambda: asyncio.sleep(0, len(tokens) == 2))
        await asyncio.sleep(2.5)  # Longer than its lease was.
        refused.append(await insert(lease.token))
        raise ValueError("a run that fails isn't delivered again")

    async with serving(layer, deliver, lease=1):
        await queue(layer, "a", 1)
        await queue(layer, "a", 2)
        await until(lambda: asyncio.sleep(0, refused))
    assert (len(tokens), refused) == (2, [False])
    assert (await key(layer))["lag"] == 0
    assert await insert(tokens[0]), "the token ended with the run"
    ended = "SELECT outcome, error FROM system.deliveries ORDER BY started_at"
    assert await layer.select(ended) == [
        {"outcome": "failed", "error": "ValueError: a run that fails isn't delivered again"},
        {"outcome": "done", "error": None},
    ]


async def test_stopping_lets_an_ack_through_and_waits_for_the_run(
    layer: Switchboard, monkeypatch: pytest.MonkeyPatch
) -> None:
    ack, acking, ran = layer.ack, asyncio.Event(), []

    async def slow_ack(lease: Lease) -> None:
        acking.set()
        await asyncio.sleep(0.1)
        await ack(lease)

    async def deliver(_: Subscription, lease: Delivery) -> None:
        await lease.ack()
        await asyncio.sleep(0.5)
        ran.append(lease.key)

    monkeypatch.setattr(layer, "ack", slow_ack)
    await layer.run_statement(subscribe("s"))
    async with serving(layer, deliver):
        await queue(layer, "a", 1)
        await asyncio.wait_for(acking.wait(), 10)
    assert ran == ["a"]
    assert (await key(layer))["lag"] == 0


async def test_a_long_delivery_keeps_its_lease(layer: Switchboard) -> None:
    done: list[int] = []

    async def deliver(_: Subscription, lease: Delivery) -> None:
        await asyncio.sleep(2.5)
        await lease.ack()
        done.append(lease.attempt)

    await layer.run_statement(subscribe("s"))
    async with serving(layer, deliver, lease=1):
        await queue(layer, "a", 1)

        async def settled() -> bool:
            return bool(done) and (await key(layer))["lag"] == 0

        await until(settled)
    assert done == [1]


async def test_losing_the_lease_stops_the_delivery(layer: Switchboard) -> None:
    started: list[Delivery] = []
    stopped = asyncio.Event()

    async def deliver(_: Subscription, lease: Delivery) -> None:
        started.append(lease)
        try:
            await asyncio.sleep(60)
        finally:
            stopped.set()

    await layer.run_statement(subscribe("s"))
    async with serving(layer, deliver, lease=1):
        await queue(layer, "a", 1)
        await until(lambda: asyncio.sleep(0, started))
        await layer.run_statement("DROP SUBSCRIPTION s")
        await asyncio.wait_for(stopped.wait(), 5)


async def test_stopping_gives_the_key_back(layer: Switchboard) -> None:
    started = asyncio.Event()

    async def deliver(_: Subscription, lease: Delivery) -> None:
        started.set()
        await asyncio.sleep(60)

    await layer.run_statement(subscribe("s"))
    async with serving(layer, deliver):
        await queue(layer, "a", 1)
        await asyncio.wait_for(started.wait(), 10)
        assert (await key(layer))["leased_by"] == layer.worker
    freed = await key(layer)
    assert (freed["leased_by"], freed["attempts"], freed["lag"]) == (None, 0, 1)


async def test_the_client_says_what_was_refused(layer: Switchboard) -> None:
    with pytest.raises(StatementFailed, match="nope"):
        await layer.run_statement("SELECT * FROM nope")
    await layer.run_statement(subscribe("s"))
    await queue(layer, "a", 1)
    [lease] = await layer.take("s", lease=60)
    await layer.ack(lease)
    await layer.extend(lease, 60)
    await layer.release(lease)
    with pytest.raises(LeaseEnded):
        await layer.extend(lease, 60)


async def test_a_runs_own_statements_come_back_to_its_key(layer: Switchboard) -> None:
    await layer.run_statement("CREATE EVENT job.checked VERSION 1 (n INT)")
    await layer.run_statement(subscribe("s"))
    delivered: list[Any] = []
    threads: set[str] = set()

    async def deliver(subscription: Subscription, lease: Delivery) -> None:
        if subscription.name == "s":
            server = layer.mcp(token=lease.token)
            sql = (
                "CREATE SUBSCRIPTION watch AS SELECT n FROM job.checked DELIVER TO CURRENT;"
                "INSERT INTO job.checked (n) VALUES (2)"
            )
            params = {"name": "run_statement", "arguments": {"sql": sql}}
            request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}
            accept = {"Accept": "application/json, text/event-stream"}
            async with httpx.AsyncClient(headers=server["headers"] | accept) as http:
                answer = (await http.post(server["url"], json=request)).json()
            assert not answer["result"]["isError"]
        threads.add(thread_id(lease))
        delivered.append((subscription.name, lease.key, lease.events[0]["n"]))
        await lease.ack()

    async with serving(layer, deliver):
        await queue(layer, "a", 1)
        await until(lambda: asyncio.sleep(0, len(delivered) == 2))
    assert delivered == [("s", "a", 1), ("watch", "a", 2)]
    assert len(threads) == 1
    [checked] = await layer.select("SELECT _appended_by, _in_response_to FROM job.checked")
    [job] = await layer.select("SELECT _id FROM job.queued")
    assert checked == {"_appended_by": "box", "_in_response_to": [job["_id"]]}
