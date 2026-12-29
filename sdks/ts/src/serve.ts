import { z } from "zod";

import { type Lease, LeaseEnded, Refused, Row, type Switchboard } from "./client.js";

/** Seconds between looks at the catalog, and before a failed call is tried again. */
const RECHECK = 1;

/**
 * How long a `take` waits. It's never cut short, because the layer may have leased a key to it
 * already, so this is also how long closing a tunnel can take.
 */
const WAIT = 5;

const Target = z.object({ name: z.string(), type: z.string(), options: Row });
export type Target = z.infer<typeof Target>;

export interface Subscription {
  name: string;
  /**
   * The subscription its keys belong to: itself, unless it was made with `DELIVER TO CURRENT`.
   * A key has one session per origin.
   */
  origin: string;
  options: Row;
  target: Target;
}

/** A row of `system.subscriptions`. */
const Listed = z.object({
  name: z.string(),
  options: Row,
  deliver_to: z.string(),
  origin: z.string().nullable(),
});

const Change = z.object({ _position: z.number() });

/** Has to stop once `signal` aborts, since another worker may have the key by then. */
export type Deliver = (
  subscription: Subscription,
  lease: Lease,
  signal: AbortSignal,
) => Promise<void>;

export interface ServeOptions {
  /** Delivers every subscription to targets of this type, or only to the `targets` named. */
  type: string;
  targets?: string[];
  /** How many keys of a subscription to deliver at once. 10 by default. */
  concurrency?: number;
  /** How many seconds to lease a key for at a time. 60 by default. */
  lease?: number;
  /** Ends `serve`, which first gives back what it holds. */
  signal: AbortSignal;
}

/**
 * Delivers subscriptions until `signal` aborts. It follows the catalog, so they can come, change
 * and go while it runs. Each gets a tunnel: a consume loop of its own.
 *
 * When `deliver` resolves, the key moves on. When it rejects, that was a failed attempt. The lease
 * is extended for as long as it runs, and the signal it gets aborts if the lease is lost anyway.
 */
export async function serve(
  layer: Switchboard,
  deliver: Deliver,
  options: ServeOptions,
): Promise<void> {
  const { signal } = options;
  const tunnels = new Map<string, Tunnel>();
  const running = new Set<Promise<void>>();
  let seen = -1;
  while (!signal.aborted) {
    try {
      // The change is read first, so one that lands in between is seen next time.
      const changed = await lastChange(layer, seen);
      if (changed !== undefined) {
        const served = await subscriptions(layer, options);
        seen = changed;
        for (const [name, tunnel] of tunnels) {
          if (served.has(name)) continue;
          tunnel.closing = true;
          tunnels.delete(name);
        }
        for (const [name, subscription] of served) {
          const open = tunnels.get(name);
          if (open) {
            open.subscription = subscription;
            continue;
          }
          const tunnel = new Tunnel(layer, deliver, subscription, options);
          tunnels.set(name, tunnel);
          const run = tunnel.run().finally(() => running.delete(run));
          running.add(run);
        }
      }
    } catch (error) {
      console.warn("couldn't read the catalog:", error);
    }
    await sleep(RECHECK, signal);
  }
  await Promise.all(running);
}

async function lastChange(layer: Switchboard, since: number): Promise<number | undefined> {
  const [last] = await layer.select(
    `SELECT _position FROM system.subscription.*, system.target.*
     WHERE _position > ${since} ORDER BY _position DESC LIMIT 1`,
  );
  return last && Change.parse(last)._position;
}

async function subscriptions(
  layer: Switchboard,
  { type, targets }: ServeOptions,
): Promise<Map<string, Subscription>> {
  // Before the targets, so none is paired with options its target had before it was made.
  const query = "SELECT name, options, deliver_to, origin FROM system.subscriptions";
  const listed = await all(layer, query, Listed);
  const served = new Map<string, Target>();
  for (const target of await all(layer, "SELECT name, type, options FROM system.targets", Target)) {
    if (target.type === type && (targets?.includes(target.name) ?? true)) {
      served.set(target.name, target);
    }
  }
  const found = new Map<string, Subscription>();
  for (const { name, options, deliver_to, origin } of listed) {
    const target = served.get(deliver_to);
    if (target) found.set(name, { name, origin: origin ?? name, options, target });
  }
  return found;
}

/** Every row of a view that has a `name`, a page at a time. */
async function all<T extends { name: string }>(
  layer: Switchboard,
  query: string,
  row: z.ZodType<T>,
): Promise<T[]> {
  const rows: T[] = [];
  for (let after = ""; ; after = rows.at(-1)?.name ?? "") {
    const [page] = await layer.runStatement(`${query} WHERE name > '${after}' ORDER BY name`);
    rows.push(...z.array(row).parse(page?.rows ?? []));
    if (!page?.truncated) return rows;
  }
}

/** The consume loop of one subscription. */
class Tunnel {
  closing = false;
  readonly #deliveries = new Set<Promise<void>>();

  constructor(
    readonly layer: Switchboard,
    readonly deliver: Deliver,
    public subscription: Subscription,
    readonly options: ServeOptions,
  ) {}

  async run(): Promise<void> {
    const { concurrency = 10, lease: seconds = 60, signal } = this.options;
    while (!this.closing && !signal.aborted) {
      const free = concurrency - this.#deliveries.size;
      if (free === 0) {
        await Promise.race(this.#deliveries);
        continue;
      }
      const { name } = this.subscription;
      const asked = performance.now();
      let leases: Lease[];
      try {
        leases = await this.layer.take(name, {
          limit: Math.min(free, 100),
          lease: seconds,
          wait: WAIT,
        });
      } catch (error) {
        console.warn(`couldn't take from ${name}:`, error);
        await sleep(RECHECK, signal);
        continue;
      }
      for (const lease of leases) {
        if (this.closing || signal.aborted) {
          await this.#giveBack(lease);
          continue;
        }
        const delivery = this.#handle(lease, asked + seconds * 1000, seconds).finally(() =>
          this.#deliveries.delete(delivery),
        );
        this.#deliveries.add(delivery);
      }
    }
    await Promise.all(this.#deliveries);
  }

  async #handle(lease: Lease, until: number, seconds: number): Promise<void> {
    const { signal: stopping } = this.options;
    const { subscription } = this;
    const about = `${subscription.name} ${JSON.stringify(lease.key)}`;
    const held = new Held(until);
    const signal = AbortSignal.any([stopping, held.lost]);
    const ended = new AbortController();
    void this.#extend(lease, held, seconds, ended.signal);
    try {
      let settle = () => this.layer.ack(lease);
      try {
        await orAborted(this.deliver(subscription, lease, signal), signal);
      } catch (error) {
        if (signal.aborted) {
          settle = () => this.#giveBack(lease);
        } else {
          console.warn(`${about} failed:`, error);
          settle = () => this.layer.release(lease, String(error));
        }
      }
      if (held.lost.aborted) {
        console.warn(`${about}: the lease was lost, so the delivery stopped`);
      }
      await this.#settle(settle, held.lost);
    } finally {
      ended.abort();
      held.done();
    }
  }

  /** Keeps the lease while its delivery runs. */
  async #extend(lease: Lease, held: Held, seconds: number, ended: AbortSignal): Promise<void> {
    while (!ended.aborted && !held.lost.aborted) {
      await sleep(seconds / 3, ended);
      if (ended.aborted) return;
      const asked = performance.now();
      try {
        await this.layer.extend(lease, seconds);
        if (!ended.aborted) held.until(asked + seconds * 1000);
      } catch (error) {
        if (error instanceof LeaseEnded) held.until(0);
        // Otherwise `held` still has the old deadline.
      }
    }
  }

  /** Acks or releases, until it gets through or the lease is lost. */
  async #settle(call: () => Promise<void>, lost: AbortSignal): Promise<void> {
    while (!lost.aborted) {
      try {
        return await call();
      } catch (error) {
        // Such as when an earlier try got through, but its answer didn't.
        if (error instanceof Refused) return;
        await sleep(RECHECK, lost);
      }
    }
  }

  async #giveBack(lease: Lease): Promise<void> {
    await this.layer.release(lease).catch(() => {}); // Otherwise it expires by itself.
  }
}

/** A lease's deadline, as this process sees it. */
class Held {
  readonly #lost = new AbortController();
  readonly lost = this.#lost.signal;
  #timer: ReturnType<typeof setTimeout> | undefined;

  constructor(deadline: number) {
    this.until(deadline);
  }

  until(deadline: number): void {
    clearTimeout(this.#timer);
    this.#timer = setTimeout(() => this.#lost.abort(), Math.max(0, deadline - performance.now()));
  }

  done(): void {
    clearTimeout(this.#timer);
  }
}

/** Resolves after `seconds`, or as soon as `signal` aborts. */
function sleep(seconds: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) return resolve();
    const done = () => {
      clearTimeout(timer);
      signal.removeEventListener("abort", done);
      resolve();
    };
    const timer = setTimeout(done, seconds * 1000);
    signal.addEventListener("abort", done);
  });
}

function orAborted(work: Promise<void>, signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    signal.throwIfAborted();
    signal.addEventListener("abort", () => reject(signal.reason), { once: true });
    work.then(resolve, reject);
  });
}
