/** What the page reads from the server. The server answers only this page, and none of it writes. */

/** @typedef {Record<string, any>} Row */

/**
 * What was defined after `position`, and who wrote what, a page at a time.
 * @param {number} position
 * @returns {AsyncGenerator<{ definitions: Row[], writes: Row[] }>}
 */
export async function* wiringAfter(position) {
  for (let after = position; ;) {
    const response = await fetch(new URL(`wiring?after=${after}`, import.meta.url));
    if (!response.ok) throw new Error(await response.text());
    const { definitions, writes } = await response.json();
    yield { definitions: definitions.rows, writes: writes.rows };
    // Where each list was cut off. Rows that come again are ones the page has.
    const cuts = [
      definitions.truncated && definitions.rows.at(-1)._position,
      writes.truncated && writes.rows.at(-1).first,
    ].filter((cut) => cut !== false);
    if (cuts.length === 0) return;
    after = Math.min(...cuts);
  }
}

/**
 * Calls `moved` with the log's last position, now and each time it grows, and `cut` when the
 * server can't be reached. The browser connects again by itself.
 * @param {(head: number) => void} moved
 * @param {() => void} cut
 */
export function followHead(moved, cut) {
  const url = new URL("../live", import.meta.url);
  url.searchParams.set("sql", "SELECT coalesce(max(_position), 0) AS head FROM log");
  const open = () => {
    const stream = new EventSource(url);
    stream.addEventListener("message", ({ data }) => moved(JSON.parse(data).rows[0].head));
    stream.addEventListener("error", () => {
      cut();
      // It gives up after an answer that isn't a stream, such as a proxy's error.
      if (stream.readyState === EventSource.CLOSED) setTimeout(open, 3000);
    });
  };
  open();
}
