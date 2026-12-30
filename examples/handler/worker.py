"""Takes what's for a target of type `mda`, and posts it to a channel of its Managed Deep Agent.

    python worker.py --target handler

The deployment answers once it has a run for a delivery, and only then is the delivery over here.
"""

import argparse
import asyncio
import logging
import os
import signal

import httpx
from switchboard_sdk import Delivery, Subscription, Switchboard, serve

logger = logging.getLogger("worker")

TARGET_TYPE = """
CREATE TARGET TYPE IF NOT EXISTS mda VERSION 1
  TARGET OPTIONS (channel_url TEXT NOT NULL)
"""

PATIENCE = 300.0
"""How long a deployment may be unreachable before that's a failed attempt, in seconds."""


class Worker:
    def __init__(self, http: httpx.AsyncClient, secret: str, pause: float = 1.0) -> None:
        if not secret:
            raise ValueError("the channel needs a secret")
        self._http = http
        self._headers = {"switchboard-secret": secret}
        self._pause = pause

    async def deliver(self, subscription: Subscription, lease: Delivery) -> None:
        """Posts a delivery until its thread has taken it.

        Its thread takes one at a time, so it can be a while. Neither that nor an outage says
        anything about the events, so they don't use up the attempts. A thread that had it before,
        because the answer or the ack got lost, says so and starts nothing.
        """
        positions = "-".join(map(str, lease.positions))
        body = {"id": f"{subscription.name}@{positions}", "events": lease.events}
        clock = asyncio.get_running_loop()
        pause, answered = self._pause, clock.time()
        while True:
            try:
                status = await self._post(subscription.target.options["channel_url"], body)
            except httpx.HTTPError as error:
                if not _is_outage(error) or clock.time() + pause > answered + PATIENCE:
                    raise
                logger.warning("%s: %r", subscription.target.name, error)
            else:
                if status in ("accepted", "duplicate"):
                    return await lease.ack()
                if status != "rejected":
                    raise RuntimeError(f"the deployment didn't start a run: {status}")
                answered = clock.time()
            await asyncio.sleep(pause)
            pause = min(pause * 2, 15)

    async def _post(self, url: str, body: object) -> str:
        answer = await self._http.post(url, json=body, headers=self._headers)
        answer.raise_for_status()
        return str(answer.json()["status"])


def _is_outage(error: httpx.HTTPError) -> bool:
    if not isinstance(error, httpx.HTTPStatusError):
        return True
    return error.response.status_code == 429 or error.response.status_code >= 500


async def main(url: str, targets: list[str] | None) -> None:
    async with Switchboard(url) as layer, httpx.AsyncClient(timeout=60) as http:
        await layer.run_statement(TARGET_TYPE)
        worker = Worker(http, os.environ["SWITCHBOARD_CHANNEL_SECRET"])
        serving = asyncio.create_task(
            serve(layer, worker.deliver, type="mda", targets=targets, concurrency=100)
        )
        for stop in (signal.SIGINT, signal.SIGTERM):
            asyncio.get_running_loop().add_signal_handler(stop, serving.cancel)
        try:
            await serving
        except asyncio.CancelledError:
            pass


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--target", action="append", dest="targets", help="serve only this one")
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    logging.getLogger("httpx").setLevel(logging.WARNING)
    asyncio.run(
        main(
            os.environ.get("SWITCHBOARD_LOCAL_URL", "http://127.0.0.1:7922"),
            parser.parse_args().targets,
        )
    )
