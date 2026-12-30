import type { Lease } from "./client.js";
import { orAborted } from "./serve.js";

const UUID = /^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$/i;
const ENCODER = new TextEncoder();
const URL_NAMESPACE = "6ba7b811-9dad-11d1-80b4-00c04fd430c8";

/**
 * The thread to deliver to, for a target type with the option `thread_id TEXT`. It's a UUID, as
 * harnesses take those: the option's own, or else the one its text always stands for. When it isn't
 * set, each key has a thread of its own.
 */
export async function threadId({ origin, key, options }: Lease): Promise<string> {
  const named = options.thread_id;
  if (typeof named !== "string") {
    return uuid5(await uuid5(URL_NAMESPACE, `switchboard:${origin}`), key);
  }
  if (UUID.test(named)) return named.toLowerCase();
  return uuid5(await uuid5(URL_NAMESPACE, "switchboard:"), named);
}

async function uuid5(namespace: string, name: string): Promise<string> {
  const prefix = namespace.replaceAll("-", "").match(/../g) ?? [];
  const bytes = [...prefix.map((byte) => Number.parseInt(byte, 16)), ...ENCODER.encode(name)];
  const hash = await crypto.subtle.digest("SHA-1", new Uint8Array(bytes));
  const hex = Array.from(new Uint8Array(hash), (byte) => byte.toString(16).padStart(2, "0")).join(
    "",
  );
  const variant = ((Number.parseInt(hex.slice(16, 18), 16) & 0x3f) | 0x80).toString(16);
  const parts = [hex.slice(0, 8), hex.slice(8, 12), `5${hex.slice(13, 16)}`];
  return [...parts, variant + hex.slice(18, 20), hex.slice(20, 32)].join("-");
}

/**
 * Lets one caller at a time have a thread, in the order they asked. Deliveries of several keys can
 * go to one thread, and the layer doesn't keep them apart. This does, within a process.
 */
export class Turns {
  readonly #last = new Map<string, Promise<void>>();

  /** Resolves when it's this caller's turn, with what ends it. Rejects if `signal` aborts first. */
  async take(threadId: string, signal: AbortSignal): Promise<() => void> {
    const before = this.#last.get(threadId) ?? Promise.resolve();
    let end = () => {};
    const ended = new Promise<void>((resolve) => {
      end = resolve;
    });
    const last = before.then(() => ended);
    this.#last.set(threadId, last);
    void last.then(() => {
      if (this.#last.get(threadId) === last) this.#last.delete(threadId);
    });
    try {
      await orAborted(before, signal);
    } catch (error) {
      end();
      throw error;
    }
    return end;
  }
}
