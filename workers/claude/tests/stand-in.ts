/**
 * Stands in for Claude Code. It speaks the stream-json protocol that the SDK was seen to speak
 * with the real one. The prompt says what the agent does: see `act`.
 */
import { appendFileSync, existsSync, mkdirSync, readFileSync } from "node:fs";
import { randomUUID } from "node:crypto";
import { join } from "node:path";
import process from "node:process";
import { createInterface } from "node:readline";
import { parseArgs } from "node:util";

import { act, callTool } from "@switchboard/sdk/testing";

const TOOL = "mcp__switchboard__switchboard_run_statement";

const { values } = parseArgs({
  strict: false,
  options: {
    resume: { type: "string" },
    "session-id": { type: "string" },
    allowedTools: { type: "string" },
    "permission-mode": { type: "string" },
    model: { type: "string" },
  },
});
const home = process.env.CLAUDE_CONFIG_DIR as string;
const cwd = process.cwd();
const project = join(home, "projects", cwd.replaceAll(/[^a-zA-Z0-9]/g, "-"));
const resumed = values.resume as string | undefined;
const id = resumed ?? (values["session-id"] as string);
const transcript = join(project, `${id}.jsonl`);
const print = (message: object) =>
  process.stdout.write(`${JSON.stringify({ ...message, session_id: id, uuid: randomUUID() })}\n`);
const result = (more: object) =>
  print({ type: "result", duration_ms: 1, num_turns: 1, total_cost_usd: 0, ...more });

if (resumed && !existsSync(transcript)) {
  const errors = [`No conversation found with session ID: ${id}`];
  result({ subtype: "error_during_execution", is_error: true, errors });
  process.exit(1);
}
if (!resumed && existsSync(transcript)) {
  console.error(`Error: Session ID ${id} is already in use.`);
  process.exit(1);
}

let server: { url: string; headers: Record<string, string> } | undefined;
for await (const line of createInterface(process.stdin)) {
  const message = JSON.parse(line);
  if (message.type === "control_request") {
    server = message.request.mcpServers.switchboard;
    const response = {
      subtype: "success",
      request_id: message.request_id,
      response: { mcp_servers_applied: true },
    };
    print({ type: "control_response", response });
    continue;
  }
  if (message.type !== "user") continue;
  mkdirSync(project, { recursive: true });
  const entry = { type: "user", uuid: randomUUID(), sessionId: id, cwd, isSidechain: false };
  const timestamp = new Date().toISOString();
  appendFileSync(
    transcript,
    `${JSON.stringify({ ...entry, timestamp, message: message.message })}\n`,
  );
  const entries = readFileSync(transcript, "utf8").trim().split("\n");
  const prompts: string[] = entries.map((said) => JSON.parse(said).message.content[0].text);
  const tools = values.allowedTools;
  const asked = { cwd, tools, mode: values["permission-mode"], model: values.model };
  appendFileSync(join(home, "turns.jsonl"), `${JSON.stringify({ prompts, ...asked })}\n`);

  print({ type: "system", subtype: "init", cwd, tools: [TOOL], mcp_servers: [] });
  const next = act(prompts);
  const say = (content: object) =>
    print({ type: "assistant", message: { role: "assistant", content: [content] } });
  if (next === "fail") {
    // The API's errors come as a success that is one.
    result({ subtype: "success", is_error: true, result: "API Error: 400 the model refused" });
    process.exit(1);
  }
  if (next === "hang") await new Promise((resolve) => setTimeout(resolve, 60_000));
  if (typeof next === "object" && server) {
    say({ type: "tool_use", id: "t1", name: TOOL, input: { sql: next.sql } });
    const answer = String(tools).split(",").includes(TOOL)
      ? { content: (await callTool(server, next.sql)).content }
      : { content: `Permission to use ${TOOL} has been denied.`, is_error: true };
    const content = [{ type: "tool_result", tool_use_id: "t1", ...answer }];
    print({ type: "user", message: { role: "user", content }, parent_tool_use_id: null });
  }
  say({ type: "text", text: "done" });
  result({ subtype: "success", is_error: false, result: "done" });
}
