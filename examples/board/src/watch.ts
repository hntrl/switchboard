/** Runs your code when something happens on the board, by subscribing to it. */
import { type Row, type Switchboard, serve } from "@switchboard/sdk";

/** One of the watchers: `query` picks the events, and each `key` has its own order and retries. */
export interface Watcher {
  name: string;
  query: string;
  key: string;
  /** What a key has once nothing more came in for a second. It stops when `signal` aborts. */
  run: (events: Row[], signal: AbortSignal) => Promise<void>;
}

/** Runs a watcher until `signal` aborts. What happens while it isn't running waits for it. */
export async function watch(
  layer: Switchboard,
  { name, query, key, run }: Watcher,
  signal: AbortSignal,
): Promise<void> {
  await layer.runStatement("CREATE TARGET TYPE IF NOT EXISTS board_watcher VERSION 1");
  const found = await layer.select(`SELECT name FROM system.subscriptions WHERE name = '${name}'`);
  if (found.length === 0)
    await layer.runStatement(`
      CREATE TARGET ${name} TYPE board_watcher;
      CREATE SUBSCRIPTION ${name} AS ${query} PARTITION BY ${key}
        COALESCE AFTER 1 SECOND DELIVER TO ${name}`);
  await serve(
    layer,
    async (_, lease, stop) => {
      await run(lease.events, stop);
      await lease.ack();
    },
    { type: "board_watcher", targets: [name], signal },
  );
}
