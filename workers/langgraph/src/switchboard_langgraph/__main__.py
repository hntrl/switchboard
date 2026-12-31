import argparse
import asyncio
import json
import logging
import os
import signal

from switchboard_sdk import Switchboard, serve

from . import TARGET_TYPE, Worker


def main() -> None:
    parser = argparse.ArgumentParser(
        prog="switchboard-langgraph",
        description="Serves targets of type `langgraph`: a thread per key, and a run per delivery.",
    )
    parser.add_argument(
        "--url",
        default=os.environ.get("SWITCHBOARD_URL", "http://127.0.0.1:7922"),
        help="the Switchboard server (SWITCHBOARD_URL)",
    )
    parser.add_argument(
        "--target",
        action="append",
        dest="targets",
        help="serve only this target. Repeatable; every `langgraph` target by default",
    )
    parser.add_argument(
        "--concurrency", type=int, default=100, help="runs at once per subscription (100)"
    )
    args = parser.parse_args()
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    logging.getLogger("httpx").setLevel(logging.WARNING)
    headers = json.loads(os.environ.get("DEPLOYMENT_HEADERS") or "{}")
    asyncio.run(_main(args.url, Worker(headers), args.targets, args.concurrency))


async def _main(url: str, worker: Worker, targets: list[str] | None, concurrency: int) -> None:
    async with Switchboard(url) as layer:
        await layer.run_statement(TARGET_TYPE)
        serving = asyncio.create_task(
            serve(layer, worker.deliver, type="langgraph", targets=targets, concurrency=concurrency)
        )
        for stop in (signal.SIGINT, signal.SIGTERM):
            asyncio.get_running_loop().add_signal_handler(stop, serving.cancel)
        try:
            await serving
        except asyncio.CancelledError:
            pass


if __name__ == "__main__":
    main()
