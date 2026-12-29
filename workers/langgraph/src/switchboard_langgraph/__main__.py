import argparse
import asyncio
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
        "--concurrency", type=int, default=10, help="deliveries at once per subscription (10)"
    )
    args = parser.parse_args()
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    logging.getLogger("httpx").setLevel(logging.WARNING)
    asyncio.run(_main(args.url, Worker(), args.targets, args.concurrency))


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
