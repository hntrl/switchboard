/**
 * Stands in for the `codex` binary. It takes the arguments the SDK passes, and prints what the
 * real one was seen to print. The prompt says what the agent does: see `act`.
 */
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { randomUUID } from "node:crypto";
import { join } from "node:path";
import process from "node:process";
import { text } from "node:stream/consumers";

import { act, callTool } from "@switchboard/sdk/testing";

const args = process.argv.slice(2);
const flag = (name: string) => args[args.indexOf(name) + 1];
const config = new Map(
  args.flatMap((arg, at) => {
    if (args[at - 1] !== "--config") return [];
    const [name = "", ...value] = arg.split("=");
    return [[name, JSON.parse(value.join("="))] as const];
  }),
);
const home = process.env.CODEX_HOME as string;
const print = (event: object) => process.stdout.write(`${JSON.stringify(event)}\n`);

const resumed = args.includes("resume") ? args.at(-1) : undefined;
const id = resumed ?? randomUUID();
const rollout = join(home, "sessions", `${id}.json`);
if (resumed && !existsSync(rollout)) {
  console.error(
    `Error: thread/resume: thread/resume failed: no rollout found for thread id ${id} (code -32600)`,
  );
  process.exit(1);
}
print({ type: "thread.started", thread_id: id });
const prompts: string[] = resumed ? JSON.parse(readFileSync(rollout, "utf8")) : [];
prompts.push(await text(process.stdin));
mkdirSync(join(home, "sessions"), { recursive: true });
writeFileSync(rollout, JSON.stringify(prompts));
const asked = { cwd: flag("--cd"), sandbox: flag("--sandbox"), model: flag("--model") };
appendFileSync(join(home, "turns.jsonl"), `${JSON.stringify({ prompts, ...asked })}\n`);

print({ type: "turn.started" });
const next = act(prompts);
if (next === "fail") {
  const message = "the model refused";
  print({ type: "error", message });
  print({ type: "turn.failed", error: { message } });
  process.exit(1);
}
if (next === "hang") await new Promise((resolve) => setTimeout(resolve, 60_000));
if (typeof next === "object") {
  const server = "mcp_servers.switchboard";
  const call = {
    id: "item_0",
    type: "mcp_tool_call",
    server: "switchboard",
    tool: "switchboard_run_statement",
    arguments: { sql: next.sql },
  };
  print({
    type: "item.started",
    item: { ...call, result: null, error: null, status: "in_progress" },
  });
  if (config.get(`${server}.default_tools_approval_mode`) === "approve") {
    const headers = `${server}.env_http_headers.`;
    const { content } = await callTool(
      {
        url: config.get(`${server}.url`),
        headers: Object.fromEntries(
          [...config]
            .filter(([name]) => name.startsWith(headers))
            .map(([name, value]) => [name.slice(headers.length), process.env[value] ?? ""]),
        ),
      },
      next.sql,
    );
    print({
      type: "item.completed",
      item: { ...call, result: { content }, error: null, status: "completed" },
    });
  } else {
    const message = "MCP tool call cancelled: interactive approval is unavailable in exec mode";
    print({
      type: "item.completed",
      item: { ...call, result: null, error: { message }, status: "failed" },
    });
  }
}
print({ type: "item.completed", item: { id: "item_1", type: "agent_message", text: "done" } });
print({
  type: "turn.completed",
  usage: { input_tokens: 1, cached_input_tokens: 0, output_tokens: 1, reasoning_output_tokens: 0 },
});
