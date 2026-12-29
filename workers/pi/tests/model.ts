/** A model for Pi: an OpenAI Chat Completions API that does what the prompt says. See `act`. */
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import type { TestContext } from "node:test";
import { json } from "node:stream/consumers";

import { type Turn, act } from "@switchboard/sdk/testing";

const TOOL = "mcp__switchboard_run__switchboard_run_statement";

/** A turn, and what Pi told the model about it. */
export type PiTurn = Turn & { system: string; tools: string[]; model: string };

interface Request {
  model: string;
  messages: { role: string; content: string | { text?: string }[] | null }[];
  tools?: { function: { name: string } }[];
}

/** Returns its URL. It adds each turn it's asked for to `turns`. */
export async function model(t: TestContext, turns: PiTurn[]): Promise<string> {
  const server = createServer(async (request, response) => {
    const { model, messages, tools = [] } = (await json(request)) as Request;
    const said = messages.map(({ role, content }) => ({
      role,
      text: typeof content === "string" ? content : (content ?? []).map((part) => part.text).join(),
    }));
    const texts = (...roles: string[]) =>
      said.filter(({ role }) => roles.includes(role)).map(({ text }) => text);
    const prompts = texts("user");
    const answered = said.at(-1)?.role === "tool";
    if (!answered) {
      const names = tools.map((tool) => tool.function.name);
      turns.push({ prompts, system: texts("system", "developer").join("\n"), tools: names, model });
    }
    const next = answered ? "end" : act(prompts);
    if (next === "hang") return;
    if (next === "fail") {
      response.writeHead(400, { "content-type": "application/json" });
      response.end(JSON.stringify({ error: { message: "the model refused" } }));
      return;
    }
    const uses = typeof next === "object";
    const call = uses && { name: TOOL, arguments: JSON.stringify({ sql: next.sql }) };
    const delta = call
      ? { tool_calls: [{ index: 0, id: "call_1", type: "function", function: call }] }
      : { content: "done" };
    response.writeHead(200, { "content-type": "text/event-stream" });
    for (const choice of [
      { delta: { role: "assistant", ...delta }, finish_reason: null },
      { delta: {}, finish_reason: uses ? "tool_calls" : "stop" },
    ]) {
      const chunk = { id: "chunk_1", object: "chat.completion.chunk", created: 0, model };
      const choices = [{ index: 0, ...choice }];
      response.write(`data: ${JSON.stringify({ ...chunk, choices })}\n\n`);
    }
    response.end("data: [DONE]\n\n");
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  return `http://127.0.0.1:${(server.address() as AddressInfo).port}/v1`;
}
