/**
 * The page's own server. A web page can only follow queries, so this one writes for it. It acts as
 * whoever started it, so it only listens on this machine and only answers its own page.
 */
import { StatementFailed } from "@switchboard/sdk";
import { type IncomingMessage, type ServerResponse } from "node:http";
import { json } from "node:stream/consumers";
import { setTimeout as sleep } from "node:timers/promises";
import { type Plugin } from "vite";
import { z } from "zod";

import { Board, Refused, setUp } from "./board.ts";
import { connect, whoami } from "./connect.ts";
import { queries, speaksFor } from "./rows.ts";

/** What the page can call, which is all that a person does here. */
const CALLS = [
  "post",
  "reply",
  "edit",
  "remove",
  "label",
  "react",
  "createTask",
  "claim",
  "renew",
  "release",
  "complete",
  "fail",
  "block",
  "unblock",
  "reopen",
  "cancel",
  "follow",
  "unfollow",
  "mark",
] as const;
export type Call = (typeof CALLS)[number];

const Body = z.object({ as: z.string(), call: z.enum(CALLS), args: z.array(z.unknown()) });

export function api(): Plugin {
  const layer = connect();
  const board = new Board(layer, whoami());

  /** Sends all that someone sees, and again each time it changes. */
  async function follow(me: string, response: ServerResponse): Promise<void> {
    await setUp(layer);
    const gone = new AbortController();
    response.on("close", () => gone.abort());
    response.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-store" });
    response.write(`event: me\ndata: ${JSON.stringify(board.me)}\n\n`);
    const following = Object.entries(queries(me)).map(async ([name, query]) => {
      for await (const rows of layer.live(query, { signal: gone.signal }))
        response.write(`event: ${name}\ndata: ${JSON.stringify(rows)}\n\n`);
    });
    await Promise.all([...following, tellIfUp(response, gone.signal)]);
  }

  /** A live query that loses Switchboard keeps trying and says nothing, so this says it. */
  async function tellIfUp(response: ServerResponse, signal: AbortSignal): Promise<void> {
    while (!signal.aborted) {
      const up = await layer.select("SELECT max(_position) AS head FROM log").then(
        () => true,
        () => false,
      );
      response.write(`event: up\ndata: ${up}\n\n`);
      await sleep(2000, undefined, { signal }).catch(() => {});
    }
  }

  async function answer(request: IncomingMessage, response: ServerResponse): Promise<void> {
    if (request.headers["sec-fetch-site"] !== "same-origin")
      throw new Refused("forbidden", "Only the board's own page can use this.");
    if (request.method === "GET") {
      const me = new URL(request.url ?? "", "http://page").searchParams.get("as") || board.me;
      return follow(me, response);
    }
    const { as, call, args } = Body.parse(await json(request));
    if (!speaksFor(board.me, as))
      throw new Refused("forbidden", `This page is ${board.me}'s, so it can't write as ${as}.`);
    const run = board.as(as)[call] as (...args: unknown[]) => Promise<unknown>;
    const result = await run.apply(board.as(as), args);
    response.setHeader("content-type", "application/json");
    response.end(JSON.stringify({ result: result ?? null }));
  }

  return {
    name: "board",
    configureServer({ middlewares }) {
      middlewares.use("/api", (request, response) => {
        answer(request, response).catch((error: unknown) => {
          const known = error instanceof Refused || error instanceof StatementFailed;
          if (!known) console.error(error);
          if (response.headersSent) return response.destroy();
          response.statusCode = known ? 400 : 500;
          response.setHeader("content-type", "application/json");
          const message = known ? error.message : "Can't reach Switchboard. Is the server running?";
          return response.end(JSON.stringify({ message }));
        });
      });
    },
  };
}
