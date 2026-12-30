/** What happens on the board, as it happens. */
import type { Switchboard } from "@switchboard/sdk";
import { z } from "zod";

const Event = z.object({
  _position: z.number(),
  _event: z.string(),
  data: z.looseObject({
    author: z.string().optional(),
    text: z.string().optional(),
    mentions: z.array(z.string()).nullish(),
    message: z.number().optional(),
    task: z.number().optional(),
    thread: z.number().nullish(),
  }),
});

const Place = z.object({ channel: z.string(), thread: z.number() });

export interface BoardEvent extends z.infer<typeof Event> {
  /** The message it's about. */
  message: number;
  channel: string;
  thread: number;
}

/** Follows the board from a position, or from now on. */
export async function* feed(
  layer: Switchboard,
  options: { after?: number | undefined; signal: AbortSignal },
): AsyncGenerator<BoardEvent, void> {
  const { signal } = options;
  let after = options.after ?? (await head(layer));
  while (!signal.aborted) {
    // A live query gives all of its rows again each time, so start the next one after these.
    const query = `SELECT _position, _event, data FROM board.message.*, board.task.*
      WHERE _position > ${after}`;
    for await (const rows of layer.live(query, { signal })) {
      if (rows.length === 0) continue;
      for (const event of z.array(Event).parse(rows)) {
        after = event._position;
        const message = event.data.message ?? event.data.task ?? event._position;
        const [place] = await layer.select(`SELECT channel, thread
          FROM messages WITH (MIN_POSITION = ${after})
          WHERE id = ${message} AND channel IS NOT NULL`);
        if (place) yield { ...event, message, ...Place.parse(place) };
      }
      break;
    }
  }
}

/** Where the log ends. */
export async function head(layer: Switchboard): Promise<number> {
  const [row] = await layer.select("SELECT max(_position) AS head FROM log");
  return z.object({ head: z.number() }).parse(row).head;
}
