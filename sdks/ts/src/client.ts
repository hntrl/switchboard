import { randomUUID } from "node:crypto";
import { hostname } from "node:os";

import { z } from "zod";

const LEASE_ENDED = -32001;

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
    attempt: z.number(),
    leased_until: z.string(),
    /** Where each event is in the log. A redelivery starts with the same ones. */
    positions: z.array(z.number()),
    events: z.array(Row),
  })
  .transform(({ lease: id, leased_until: leasedUntil, ...rest }) => ({ id, leasedUntil, ...rest }));

/** A key that's this worker's until `leasedUntil`, and what to deliver for it. */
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

/** An MCP server, as harnesses take it. */
export interface McpServer {
  type: "http";
  url: string;
  headers: Record<string, string>;
}

/** A connection to the layer. Times are in seconds. */
export class Switchboard {
  /** What `system.keys` shows for a leased key, so each process needs its own. */
  readonly worker: string;
  readonly #url: string;

  constructor(url = "http://127.0.0.1:7922", options: { worker?: string } = {}) {
    this.#url = url;
    this.worker = options.worker ?? `${hostname()}-${process.pid}-${randomUUID().slice(0, 8)}`;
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
    const params = { name: "switchboard_run_statement", arguments: { sql } };
    const answer = ToolAnswer.parse(await this.#call("/mcp", "tools/call", params));
    if (answer.isError) throw new StatementFailed(answer.content[0]?.text);
    return answer.structuredContent.results;
  }

  /** Runs one query, and returns its rows. */
  async select(sql: string): Promise<Row[]> {
    const [result] = await this.runStatement(sql);
    return result?.rows ?? [];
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

  /** Moves the key past the lease's events, and frees it. */
  async ack(lease: Lease): Promise<void> {
    await this.#call("/worker", "subscriptions/ack", { lease: lease.id });
  }

  /** Keeps the key for `duration` seconds from now. */
  async extend(lease: Lease, duration: number): Promise<void> {
    await this.#call("/worker", "subscriptions/extend", { lease: lease.id, duration });
  }

  /** Frees the key where it is. With an `error`, that was a failed attempt. */
  async release(lease: Lease, error?: string): Promise<void> {
    await this.#call("/worker", "subscriptions/release", { lease: lease.id, error });
  }

  /** Throws `Refused` for the layer's own errors, and anything else when it can't be reached. */
  async #call(path: string, method: string, params: object): Promise<unknown> {
    const response = await fetch(new URL(path, this.#url), {
      method: "POST",
      headers: {
        "content-type": "application/json",
        accept: "application/json, text/event-stream",
        "switchboard-caller": this.worker,
      },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
      // `take` holds the request open for up to 30 seconds.
      signal: AbortSignal.timeout(60_000),
    });
    if (!response.ok) throw new Error(`${path} answered ${response.status}`);
    const answer = Answer.parse(await response.json());
    if ("result" in answer) return answer.result;
    const { code, message } = answer.error;
    throw new (code === LEASE_ENDED ? LeaseEnded : Refused)(message);
  }
}
