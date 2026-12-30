/** A model for the real Claude Code: an Anthropic Messages API that does what the prompt says. */
import { act } from "@switchboard/sdk/testing";
import { type Transcript } from "@switchboard/sdk/transcript";
import { createServer } from "node:http";
import { type AddressInfo } from "node:net";
import { json } from "node:stream/consumers";
import { type TestContext } from "node:test";
import { isDeepStrictEqual } from "node:util";

const TOOL = "mcp__switchboard__run_statement";

interface Message {
  role: string;
  content: string | { type: string; text?: string }[];
}

/** Returns its URL. It notes each turn it's asked for, and what it calls. */
export async function model(t: TestContext, note: Transcript["note"]): Promise<string> {
  let turns = 0;
  let asked: string[] = [];
  const server = createServer(async (request, response) => {
    if (request.method !== "POST" || !/^\/v1\/messages(\?|$)/.test(request.url ?? "")) {
      response.writeHead(404).end();
      return;
    }
    const { messages, tools = [] } = (await json(request)) as {
      messages: Message[];
      tools?: { name: string }[];
    };
    const blocks = messages.flatMap(({ role, content }) =>
      role !== "user"
        ? []
        : typeof content === "string"
          ? [{ type: "text", text: content }]
          : content,
    );
    // Claude Code adds messages of its own.
    const texts = blocks.map((block) => block.text ?? "");
    const prompts = texts.filter((text) => text.includes("The events, oldest first"));
    const last = messages.findLast((message) => message.role === "user");
    const answered = JSON.stringify(last).includes('"tool_result"');
    const isAgent = tools.some((tool) => tool.name === TOOL);
    // It asks again by itself when it's refused.
    if (isAgent && !answered && !isDeepStrictEqual(asked, prompts)) {
      turns += 1;
      asked = prompts;
      note({ asked });
    }
    const start = Date.now();
    const next = isAgent && !answered ? await act(prompts) : "end";
    if (typeof next === "object") note({ call: next.sql, after: Date.now() - start });
    if (next === "fail") {
      const error = { type: "invalid_request_error", message: "the model refused" };
      response.writeHead(400, { "content-type": "application/json" });
      response.end(JSON.stringify({ type: "error", error }));
      return;
    }
    const uses = typeof next === "object";
    const block = uses
      ? { type: "tool_use", id: `tool_${turns}`, name: TOOL, input: {} }
      : { type: "text", text: "" };
    const delta = uses
      ? { type: "input_json_delta", partial_json: JSON.stringify({ sql: next.sql }) }
      : { type: "text_delta", text: "done" };
    const usage = { input_tokens: 1, output_tokens: 1 };
    const message = { id: "message_1", type: "message", role: "assistant", model: "script", usage };
    response.writeHead(200, { "content-type": "text/event-stream" });
    for (const event of [
      { type: "message_start", message: { ...message, content: [], stop_reason: null } },
      { type: "content_block_start", index: 0, content_block: block },
      { type: "content_block_delta", index: 0, delta },
      { type: "content_block_stop", index: 0 },
      { type: "message_delta", delta: { stop_reason: uses ? "tool_use" : "end_turn" }, usage },
      { type: "message_stop" },
    ]) {
      response.write(`event: ${event.type}\ndata: ${JSON.stringify(event)}\n\n`);
    }
    response.end();
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => {
    server.closeAllConnections();
    server.close();
  });
  return `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
}
