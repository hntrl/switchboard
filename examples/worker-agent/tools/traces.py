"""The agent's own traces in LangSmith."""

import json
from datetime import UTC, datetime, timedelta

from langchain.tools import tool
from langchain_core.tools import ToolException
from langsmith import AsyncClient, omit
from langsmith.types import RunSelectField
from langsmith.utils import get_tracer_project

SUMMARY: list[RunSelectField] = [
    "ID",
    "TRACE_ID",
    "PROJECT_ID",
    "THREAD_ID",
    "NAME",
    "RUN_TYPE",
    "STATUS",
    "START_TIME",
    "LATENCY_SECONDS",
    "TOTAL_TOKENS",
    "TOTAL_COST",
    "ERROR_PREVIEW",
    "INPUTS_PREVIEW",
    "OUTPUTS_PREVIEW",
]
DETAILS: list[RunSelectField] = ["ERROR", "INPUTS", "OUTPUTS"]
PAGE = 50


@tool
async def read_traces(
    trace_id: str | None = None,
    run_id: str | None = None,
    filter: str | None = None,
    hours: int = 24,
) -> str:
    """Reads the traces of your own runs, newest first, and at most 50 of them.

    Without a `trace_id` it lists the traces, and with one the steps in that trace. The `run_id` of
    a step gives all of its inputs and outputs. `filter` is in LangSmith's syntax, such as
    `status:error` or `run_type:llm AND latency:>5`. It goes back `hours`.
    """
    # The deployment's key can read the whole workspace, so the project isn't the model's to say.
    name = get_tracer_project(return_default_value=False)
    if not name:
        raise ToolException("this deployment isn't traced")
    async with AsyncClient() as langsmith:
        project = str((await langsmith.read_project(project_name=name)).id)
        page = await langsmith.runs.query_v2(
            project_ids=[project],
            ids=[run_id] if run_id else omit,
            trace_id=trace_id or omit,
            is_root=omit if run_id or trace_id else True,
            filter=filter or omit,
            min_start_time=datetime.now(UTC) - timedelta(hours=hours),
            page_size=PAGE,
            selects=[*SUMMARY, *DETAILS] if run_id else SUMMARY,
        )
    runs = [run for run in page.items if run.project_id == project]
    if len(runs) < len(page.items):
        raise ToolException("that's in another project, and you can only read your own")
    return json.dumps([run.model_dump(mode="json", exclude_none=True) for run in runs])
