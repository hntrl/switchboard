"""Runs SQL files on the Switchboard server, in order: `apply.py sql/tasks.sql sql/routes.sql`."""

import asyncio
import os
import re
import sys
from collections.abc import Mapping
from pathlib import Path

from switchboard_sdk import Switchboard


async def apply(layer: Switchboard, file: Path, settings: Mapping[str, str]) -> int:
    """Runs a file, with each `${NAME}` replaced, and says how many statements it had."""
    # The comments name placeholders too.
    sql = re.sub(r"^--.*$", "", file.read_text(), flags=re.MULTILINE)

    def value(placeholder: re.Match[str]) -> str:
        name = placeholder[1]
        if not settings.get(name):
            raise SystemExit(f"{name} isn't set")
        # They're all inside SQL strings.
        return settings[name].replace("'", "''")

    return len(await layer.run_statement(re.sub(r"\$\{([A-Z_]+)\}", value, sql)))


async def main(files: list[str]) -> None:
    async with Switchboard(
        os.environ.get("SWITCHBOARD_LOCAL_URL", "http://127.0.0.1:7922")
    ) as layer:
        for file in files:
            print(f"{file}: {await apply(layer, Path(file), os.environ)} statements")


if __name__ == "__main__":
    asyncio.run(main(sys.argv[1:]))
