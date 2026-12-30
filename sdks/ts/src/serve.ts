import { z } from "zod";

import { type Lease, LeaseEnded, Refused, Row, type Switchboard } from "./client.js";
import { sleep } from "./sleep.js";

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
  target: Target;
}

/** A row of `system.subscriptions`. */
const Listed = z.object({
  name: z.string(),
  deliver_to: z.string(),
});

const Change = z.object({ _position: z.number() });

export interface Delivery extends Lease {
  /**
   * Says that the harness has taken the events, so they won't be delivered again and the key can
   * go on. Nothing aborts the delivery from then on. Rejects if the lease had already ended.
   */
  ack(): Promise<void>;
}

/** Has to stop once `signal` aborts, since another worker may have the key by then. */
export type Deliver = (
  subscription: Subscription,
  lease: Delivery,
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
  /** Ends `serve`, which first gives back what isn't acked, and waits for the runs that are. */
  signal: AbortSignal;
}

/**
 * Delivers subscriptions until `signal` aborts. It follows the catalog, so they can come, change
 * and go while it runs. Each gets a tunnel: a consume loop of its own.
 *
 * `deliver` acks the lease once its harness has the events, and resolves when the run is over. If it
 * ends without an ack, that was a failed attempt. The lease, and then the run's token, is extended
 * until it ends. The signal it gets aborts if the lease is lost anyway, or `serve` has to stop.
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
  const query = "SELECT name, deliver_to FROM system.subscriptions";
  const listed = await all(layer, query, Listed);
  const served = new Map<string, Target>();
  for (const target of await all(layer, "SELECT name, type, options FROM system.targets", Target)) {
    if (target.type === type && (targets?.includes(target.name) ?? true)) {
      served.set(target.name, target);
    }
  }
  const found = new Map<string, Subscription>();
  for (const { name, deliver_to } of listed) {
    const target = served.get(deliver_to);
    if (target) found.set(name, { name, target });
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
  /** How many of them are acked. */
  #going = 0;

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
    if (this.#going > 0) {
      console.warn(`${this.subscription.name}: waiting for ${this.#going} runs to end`);
    }
    await Promise.all(this.#deliveries);
  }

  async #handle(lease: Lease, until: number, seconds: number): Promise<void> {
    const { signal: stopping } = this.options;
    const { subscription } = this;
    const about = `${subscription.name} ${JSON.stringify(lease.key)}`;
    const held = new Held(until);
    const stopped = AbortSignal.any([stopping, held.lost]);
    const stop = new AbortController();
    const abort = () => stop.abort(stopped.reason);
    stopped.addEventListener("abort", abort);
    if (stopped.aborted) abort();
    let acked = false;
    const ack = async () => {
      // From here on the events may be the harness's, so its run isn't stopped any more.
      stopped.removeEventListener("abort", abort);
      held.done();
      await insist(() => this.layer.ack(lease));
      if (!acked) this.#going += 1;
      acked = true;
    };
    const ended = new AbortController();
    void this.#extend(lease, held, seconds, ended.signal);
    let problem: string | undefined;
    try {
      const { signal } = stop;
      await orAborted(this.deliver(subscription, { ...lease, ack }, signal), signal);
      if (!acked) problem = "the delivery ended without an ack";
    } catch (error) {
      if (!stop.signal.aborted) {
        console.warn(`${about} failed:`, error);
        problem = String(error);
      }
    }
    try {
      if (acked || problem === undefined) {
        if (acked) this.#going -= 1;
        // A lost lease counts as a failed attempt, so it's left to run out.
        if (held.lost.aborted)
          console.warn(`${about}: the lease was lost, so the delivery stopped`);
        else await this.#giveBack(lease, problem);
      } else {
        await insist(() => this.layer.release(lease, problem), held.lost);
      }
    } catch {
      // Refused or lost, so it ends by itself.
    } finally {
      ended.abort();
      held.done();
    }
  }

  /** Keeps the lease, or the run's token, while the delivery goes on. */
  async #extend(lease: Lease, held: Held, seconds: number, ended: AbortSignal): Promise<void> {
    while (!ended.aborted && !held.lost.aborted) {
      await sleep(seconds / 3, ended);
      if (ended.aborted) return;
      const asked = performance.now();
      try {
        await this.layer.extend(lease, seconds);
        if (!ended.aborted) held.until(asked + seconds * 1000);
      } catch (error) {
        if (error instanceof LeaseEnded) return held.until(0);
        // Otherwise `held` still has the old deadline.
      }
    }
  }

  async #giveBack(lease: Lease, problem?: string): Promise<void> {
    await this.layer.release(lease, problem).catch(() => {}); // Otherwise it expires by itself.
  }
}

/** A lease's deadline, as this process sees it. */
class Held {
  readonly #lost = new AbortController();
  readonly lost = this.#lost.signal;
  #timer: ReturnType<typeof setTimeout> | undefined;
  #isDone = false;

  constructor(deadline: number) {
    this.until(deadline);
  }

  until(deadline: number): void {
    if (this.#isDone) return;
    clearTimeout(this.#timer);
    this.#timer = setTimeout(() => this.#lost.abort(), Math.max(0, deadline - performance.now()));
  }

  /** Forgets the deadline. */
  done(): void {
    this.#isDone = true;
    clearTimeout(this.#timer);
  }
}

/** Calls the layer until it answers, or `lost` aborts. */
async function insist(
  call: () => Promise<void>,
  lost = new AbortController().signal,
): Promise<void> {
  for (;;) {
    lost.throwIfAborted();
    try {
      return await call();
    } catch (error) {
      if (error instanceof Refused) throw error;
      await sleep(RECHECK, lost);
    }
  }
}

/** What `work` comes to, unless `signal` aborts first. */
export function orAborted(work: Promise<void>, signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    signal.throwIfAborted();
    signal.addEventListener("abort", () => reject(signal.reason), { once: true });
    work.then(resolve, reject);
  });
}
