import { z } from "zod";

import { sleep } from "./sleep.js";

const LEASE_ENDED = -32001;

/** Seconds before a live read that dropped is tried again. */
const RETRY = 1;

/** Seconds a connection can hear nothing. The layer says something every 15. */
const SILENCE = 45;

/** The layer refused a call. */
export class Refused extends Error {}

/** The lease isn't this worker's any more, so its key may be with another one. */
export class LeaseEnded extends Refused {}

/** A statement failed. The ones before it in the same text took effect. */
export class StatementFailed extends Error {}

export const Row = z.record(z.string(), z.unknown());
export type Row = z.infer<typeof Row>;

const Lease = z
  .object({
    lease: z.string(),
    /** For the run this delivery starts: see `mcp`. */
    token: z.string(),
    key: z.string(),
    /** The subscription the key belongs to. It's another one after `DELIVER TO CURRENT`. */
    origin: z.string(),
    /** What the subscription's `WITH` comes to for these events, and defaults for the rest. */
    options: Row,
    attempt: z.number(),
    leased_until: z.string(),
    /** Where each event is in the log. A redelivery starts with the same ones. */
    positions: z.array(z.number()),
    events: z.array(Row),
  })
  .transform(({ lease: id, leased_until: leasedUntil, ...rest }) => ({ id, leasedUntil, ...rest }));

/** A key that's this worker's until it's acked or `leasedUntil`, and what to deliver for it. */
export type Lease = z.infer<typeof Lease>;

const Taken = z.object({ leases: z.array(Lease) });

const Result = z.looseObject({
  rows: z.array(Row).optional(),
  truncated: z.boolean().optional(),
});

/** What a statement answers. A query has `rows`. */
export type Result = z.infer<typeof Result>;

const ToolAnswer = z.discriminatedUnion("isError", [
  z.object({ isError: z.literal(true), content: z.array(z.object({ text: z.string() })) }),
  z.object({
    isError: z.literal(false),
    structuredContent: z.object({ results: z.array(Result) }),
  }),
]);

const Answer = z.union([
  z.object({ error: z.object({ code: z.number(), message: z.string() }) }),
  z.object({ result: z.unknown() }),
]);

const Live = z.object({ rows: z.array(Row) });

/** What an `events/stream` brings: notifications, and an answer without a `method` at the end. */
const Streamed = z.object({
  method: z.string().optional(),
  params: z.object({ heartbeatMs: z.number().optional() }).optional(),
  error: z.object({ message: z.string() }).optional(),
});

/** An MCP server, as harnesses take it. */
export interface McpServer {
  type: "http";
  url: string;
  headers: Record<string, string>;
}

/** A connection to the layer. Times are in seconds. */
export class Switchboard {
  /** What `system.keys` shows for a leased key, so each process needs its own. Random by default. */
  readonly worker: string;
  readonly #url: string;

  constructor(url = "http://127.0.0.1:7922", options: { worker?: string } = {}) {
    this.#url = url;
    this.worker = options.worker ?? randomName();
  }

  /**
   * The layer's MCP server for one run, to mount in the harness. `token` is the lease's. What the
   * run writes through it says which events it's in response to, and `DELIVER TO CURRENT` comes
   * back to its key.
   */
  mcp({ token }: { token: string }): McpServer {
    const url = new URL("/mcp", this.#url).href;
    return { type: "http", url, headers: { "Switchboard-Token": token } };
  }

  /** Runs statements, and returns the result of each. */
  async runStatement(sql: string): Promise<Result[]> {
    const params = { name: "run_statement", arguments: { sql } };
    const answer = ToolAnswer.parse(await this.#call("/mcp", "tools/call", params));
    if (answer.isError) throw new StatementFailed(answer.content[0]?.text);
    return answer.structuredContent.results;
  }

  /** Runs one query, and returns its rows. */
  async select(sql: string): Promise<Row[]> {
    const [result] = await this.runStatement(sql);
    return result?.rows ?? [];
  }

  /**
   * Runs one query, and yields its rows: now, and again each time they change. It works in a web
   * page too, if the layer allows the page's origin. When the connection drops, it connects again
   * and yields the rows as they are then. It ends when `signal` aborts, and throws if the layer
   * refuses the query.
   */
  async *live(sql: string, options: { signal?: AbortSignal } = {}): AsyncGenerator<Row[], void> {
    const { signal = new AbortController().signal } = options;
    const url = new URL("/live", this.#url);
    url.searchParams.set("sql", sql);
    while (!signal.aborted) {
      for await (const message of messages("a live read", new Request(url), signal)) {
        yield Live.parse(JSON.parse(message)).rows;
        if (signal.aborted) return;
      }
      await sleep(RETRY, signal);
    }
  }

  /**
   * For `serve`: yields once it's streaming every one of `events`, and then each time some have
   * been appended. It ends when `signal` aborts or any of the streams does, and throws if the layer
   * refuses one.
   *
   * @internal
   */
  async *changes(events: string[], signal: AbortSignal): AsyncGenerator<void, void> {
    const closed = new AbortController();
    const stopped = AbortSignal.any([signal, closed.signal]);
    let opening = events.length;
    let isChanged = false;
    let hasEnded = false;
    let wake = () => {};
    const follow = async (event: string) => {
      const params = { name: event };
      const request = this.#request("/mcp", "events/stream", params, { "mcp-name": event });
      const limits = { silence: SILENCE };
      for await (const message of messages(`the stream of ${event}`, request, stopped, limits)) {
        const { method, params, error } = Streamed.parse(JSON.parse(message));
        if (error) throw new Refused(error.message);
        if (method === "notifications/events/active") {
          opening -= 1;
          // It's gone if it misses three heartbeats.
          if (params?.heartbeatMs) limits.silence = (params.heartbeatMs * 3) / 1000;
        } else if (method !== "notifications/events/event") {
          continue;
        }
        if (opening > 0) continue;
        isChanged = true;
        wake();
      }
    };
    const ended = Promise.race(events.map(follow)).finally(() => {
      hasEnded = true;
      wake();
    });
    ended.catch(() => {}); // It's awaited below, unless the caller leaves first.
    try {
      for (;;) {
        if (!isChanged && !hasEnded) await new Promise<void>((resolve) => (wake = resolve));
        if (hasEnded) return await ended;
        isChanged = false;
        yield;
      }
    } finally {
      closed.abort();
    }
  }

  /** Leases up to `limit` keys for `lease` seconds, waiting up to `wait` for one. */
  async take(
    subscription: string,
    options: { lease: number; limit?: number; wait?: number },
  ): Promise<Lease[]> {
    const { lease, limit = 1, wait = 0 } = options;
    const params = { subscription, limit, lease, wait };
    return Taken.parse(await this.#call("/worker", "subscriptions/take", params)).leases;
  }

  /** Moves the key past the lease's events, and frees it. Its token goes on working. */
  async ack(lease: Lease): Promise<void> {
    await this.#call("/worker", "subscriptions/ack", { lease: lease.id });
  }

  /** Keeps the key for `duration` seconds from now, or the token once it's acked. */
  async extend(lease: Lease, duration: number): Promise<void> {
    await this.#call("/worker", "subscriptions/extend", { lease: lease.id, duration });
  }

  /**
   * Frees the key where it is. With an `error`, that was a failed attempt. Once it's acked, this
   * only ends the token.
   */
  async release(lease: Lease, error?: string): Promise<void> {
    await this.#call("/worker", "subscriptions/release", { lease: lease.id, error });
  }

  /** Throws `Refused` for the layer's own errors, and anything else when it can't be reached. */
  async #call(path: string, method: string, params: object): Promise<unknown> {
    // `take` holds the request open for up to 30 seconds.
    const signal = AbortSignal.timeout(60_000);
    const response = await fetch(this.#request(path, method, params), { signal });
    if (!response.ok) throw new Error(`${path} answered ${response.status}`);
    const answer = Answer.parse(await response.json());
    if ("result" in answer) return answer.result;
    const { code, message } = answer.error;
    throw new (code === LEASE_ENDED ? LeaseEnded : Refused)(message);
  }

  #request(path: string, method: string, params: object, headers?: Record<string, string>) {
    return new Request(new URL(path, this.#url), {
      method: "POST",
      headers: {
        "content-type": "application/json",
        accept: "application/json, text/event-stream",
        "switchboard-caller": this.worker,
        ...headers,
      },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
    });
  }
}

/**
 * What a connection brings, until it drops or hears nothing for `limits.silence` seconds, which can
 * change as it goes. Throws only if the layer refuses it. `what` it's for goes in the warnings.
 */
async function* messages(
  what: string,
  request: Request,
  stopped: AbortSignal,
  limits = { silence: SILENCE },
): AsyncGenerator<string, void> {
  const closed = new AbortController();
  const signal = AbortSignal.any([stopped, closed.signal]);
  /** `undefined` if the connection dropped, or was silent for so long that it must have. */
  const alive = async <T>(next: Promise<T>): Promise<T | undefined> => {
    const timer = setTimeout(
      () => closed.abort(new Error("it went silent")),
      limits.silence * 1000,
    );
    try {
      return await next;
    } catch (error) {
      if (!stopped.aborted) console.warn(`${what} dropped, and is tried again:`, error);
      return undefined;
    } finally {
      clearTimeout(timer);
    }
  };
  try {
    const response = await alive(fetch(request, { signal }));
    if (!response) return;
    if (response.status >= 400 && response.status < 500) {
      const why = await alive(response.text());
      if (why === undefined) return;
      throw new (response.status === 400 ? StatementFailed : Refused)(why);
    }
    if (!response.ok || !response.body) {
      console.warn(`${what} is tried again: ${request.url} answered ${response.status}`);
      return;
    }
    // A stream that can't start is answered like any other call.
    if (response.headers.get("content-type")?.startsWith("application/json")) {
      const answer = await alive(response.text());
      if (answer !== undefined) yield answer;
      return;
    }
    const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
    let text = "";
    for (;;) {
      const chunk = await alive(reader.read());
      if (!chunk || chunk.done) return;
      const lines = (text + chunk.value).split("\n");
      text = lines.pop() ?? "";
      for (const line of lines) if (line.startsWith("data: ")) yield line.slice(6);
    }
  } finally {
    closed.abort();
  }
}

/** `crypto.randomUUID` isn't there for a page served over `http`. */
function randomName(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}
