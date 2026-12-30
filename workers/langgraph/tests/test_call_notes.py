"""The spec's `call_notes` example, from the insert to the run."""

import asyncio
import os
import signal
import sys
from uuid import NAMESPACE_URL, uuid4, uuid5

from langgraph_sdk import get_client
from switchboard_sdk import Switchboard, serve

from switchboard_langgraph import TARGET_TYPE, Worker

CALLS = """
CREATE EVENT gong.transcript.created VERSION 1 (call_id TEXT NOT NULL, text TEXT);
CREATE EVENT gong.transcript.updated VERSION 1 (call_id TEXT NOT NULL, text TEXT);
"""

CALL_NOTES = """
CREATE SUBSCRIPTION call_notes AS
  SELECT * FROM gong.transcript.created, gong.transcript.updated
  PARTITION BY call_id
  DELIVER TO call_notes_agent;
"""


async def test_a_transcript_reaches_its_calls_thread(layer_url: str, url: str) -> None:
    async with Switchboard(layer_url) as layer:
        await layer.run_statement(CALLS)
        worker = await asyncio.create_subprocess_exec(
            sys.executable, "-m", "switchboard_langgraph", "--url", layer_url, env=os.environ
        )
        try:
            await asyncio.wait_for(called_type(layer), 20)
            await layer.run_statement(
                "CREATE TARGET call_notes_agent TYPE langgraph "
                f"OPTIONS (deployment_url = '{url}', assistant = 'call-notes')"
            )
            await layer.run_statement(CALL_NOTES)
            for event, call, text in [
                ("created", "42", "hello"),
                ("created", "43", "hi"),
                ("updated", "42", "hello again"),
            ]:
                await layer.run_statement(
                    f"INSERT INTO gong.transcript.{event} (call_id, text) "
                    f"VALUES ('{call}', '{text}')"
                )
            await asyncio.wait_for(delivered(layer), 30)
            [target] = await layer.select("SELECT * FROM system.targets")
            assert (target["workers_online"], target["backlog"]) == (1, 0)
        finally:
            worker.send_signal(signal.SIGTERM)
            assert await asyncio.wait_for(worker.wait(), 15) == 0

        client = get_client(url=url, api_key=None)
        for call, said in {"42": ["hello", "hello again"], "43": ["hi"]}.items():
            thread = str(uuid5(uuid5(NAMESPACE_URL, "switchboard:call_notes"), call))
            runs = await client.runs.list(thread)
            assert len(runs) == len(said)
            await client.runs.join(thread, runs[0]["run_id"])
            events = (await client.threads.get(thread))["values"]["events"]
            assert [event["text"] for event in events] == said


async def test_what_a_graph_records_names_the_events_it_was_given(layer_url: str, url: str) -> None:
    async with Switchboard(layer_url) as layer:
        await layer.run_statement(TARGET_TYPE)
        await layer.run_statement(
            "CREATE EVENT job.queued VERSION 1 (does TEXT, layer TEXT, sql TEXT);"
            "CREATE EVENT job.done VERSION 1 (n INT);"
            "CREATE TARGET box TYPE langgraph "
            f"OPTIONS (deployment_url = '{url}', assistant = 'call-notes');"
            f"CREATE SUBSCRIPTION jobs AS SELECT * FROM job.queued DELIVER TO box "
            f"WITH (thread_id = '{uuid4()}');"
            # The second run waits for the first in the deployment's queue, long after its ack.
            "INSERT INTO job.queued (_id, does) VALUES ('first', 'wait');"
            "INSERT INTO job.queued (_id, does, layer, sql) "
            f"VALUES ('second', 'record', '{layer_url}/mcp', 'INSERT INTO job.done (n) VALUES (1)')"
        )
        serving = asyncio.create_task(serve(layer, Worker().deliver, type="langgraph"))
        try:
            async with asyncio.timeout(20):
                while not (done := await layer.select("SELECT * FROM job.done")):
                    await asyncio.sleep(0.1)
        finally:
            serving.cancel()
            await asyncio.gather(serving, return_exceptions=True)
    assert [(row["_appended_by"], row["_in_response_to"]) for row in done] == [("box", ["second"])]


async def called_type(layer: Switchboard) -> None:
    while not await layer.select("SELECT name FROM system.target_types"):
        await asyncio.sleep(0.1)


async def delivered(layer: Switchboard) -> None:
    while True:
        keys = await layer.select("SELECT key, lag FROM system.keys ORDER BY key")
        if keys == [{"key": "42", "lag": 0}, {"key": "43", "lag": 0}]:
            return
        await asyncio.sleep(0.1)
