/** A model for the real Codex: an OpenAI Responses API that does what the prompt says. */
import { act } from "@switchboard/sdk/testing";
import { type Transcript } from "@switchboard/sdk/transcript";
import { createServer } from "node:http";
import { type AddressInfo } from "node:net";
import { json } from "node:stream/consumers";
import { type TestContext } from "node:test";

interface Item {
  type: string;
  role?: string;
  content?: { text?: string }[];
}

/** Returns its URL. It notes each turn it's asked for, and what it calls. */
export async function model(t: TestContext, note: Transcript["note"]): Promise<string> {
  let turns = 0;
  const server = createServer(async (request, response) => {
    if (request.method !== "POST" || !request.url?.endsWith("/responses")) {
      response.writeHead(404).end();
      return;
    }
    const { input } = (await json(request)) as { input: Item[] };
    const said = input.filter((item) => item.role === "user");
    const texts = said.flatMap((item) => item.content ?? []).map(({ text = "" }) => text);
    // Codex adds messages of its own.
    const prompts = texts.filter((text) => text.includes("The events, oldest first"));
    const answered = input.at(-1)?.type === "function_call_output";
    if (!answered) {
      turns += 1;
      note({ asked: prompts });
    }
    const start = Date.now();
    const next = answered ? "end" : await act(prompts);
    if (typeof next === "object") note({ call: next.sql, after: Date.now() - start });
    if (next === "fail") {
      response.writeHead(400, { "content-type": "application/json" });
      response.end(JSON.stringify({ error: { message: "the model refused" } }));
      return;
    }
    const item =
      typeof next === "object"
        ? {
            type: "function_call",
            id: "f1",
            call_id: `call_${turns}`,
            namespace: "mcp__switchboard",
            name: "run_statement",
            arguments: JSON.stringify({ sql: next.sql }),
          }
        : {
            type: "message",
            role: "assistant",
            id: "message_1",
            content: [{ type: "output_text", text: "done" }],
          };
    const usage = { input_tokens: 1, output_tokens: 1, total_tokens: 2 };
    response.writeHead(200, { "content-type": "text/event-stream" });
    for (const event of [
      { type: "response.created", response: { id: "r1" } },
      { type: "response.output_item.done", item },
      { type: "response.completed", response: { id: "r1", usage } },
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
  return `http://127.0.0.1:${(server.address() as AddressInfo).port}/v1`;
}
