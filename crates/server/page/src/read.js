/** Every read the page makes. The server answers them only for this page, and none of them writes. */

/** @typedef {Record<string, any>} Row */

/**
 * An event, without its data: a page of them stays small however long the events are.
 * @typedef {object} LogEvent
 * @property {number} _position
 * @property {string} _event
 * @property {string} _id
 * @property {string} _appended_by
 * @property {string} _recorded_at
 * @property {string[] | null} _in_response_to
 */

export const COLUMNS = "_position, _event, _id, _appended_by, _recorded_at, _in_response_to";

/** How many events are read at a time. */
const PAGE = 200;

/** How many pages are kept. */
const KEPT = 50;

/**
 * @param {string} path
 * @param {Record<string, string>} query
 * @returns {Promise<{ rows: Row[], truncated: boolean }>}
 */
async function get(path, query) {
  const url = new URL(path, import.meta.url);
  url.search = new URLSearchParams(query).toString();
  const response = await fetch(url);
  if (!response.ok) throw new Error(await response.text());
  return response.json();
}

/**
 * One SELECT's rows, up to 1,000.
 * @param {string} sql
 */
export const select = async (sql) => (await get("read", { sql })).rows;

/** @param {string} value */
export const text = (value) => `'${value.replaceAll("'", "''")}'`;

/**
 * What was created, altered and dropped after `position`, with what each query reads.
 * @param {number} position
 */
export async function wiringAfter(position) {
  const found = [];
  for (let after = position; ;) {
    const { rows, truncated } = await get("wiring", { after: String(after) });
    found.push(...rows);
    if (!truncated) return found;
    after = rows.at(-1)?.["_position"];
  }
}

/** The log, read a page at a time as it's looked at. */
export class Log {
  /** @type {Map<number, Promise<Row[]>>} */
  #pages = new Map();

  /**
   * The event at `position`, which the log has got to.
   * @param {number} position
   * @returns {Promise<LogEvent | undefined>}
   */
  async at(position) {
    const first = position - ((position - 1) % PAGE);
    const find = async () => {
      const rows = await this.#page(first);
      return /** @type {LogEvent | undefined} */ (
        rows.find((row) => row["_position"] === position)
      );
    };
    const found = await find();
    if (found) return found;
    // The page was read before the log got there.
    this.#pages.delete(first);
    return find();
  }

  /** @param {number} first */
  #page(first) {
    let page = this.#pages.get(first);
    if (!page) {
      page = select(
        `SELECT ${COLUMNS} FROM log WHERE _position >= ${first} AND _position < ${first + PAGE}`,
      );
      page.catch(() => this.#pages.delete(first));
      this.#pages.set(first, page);
      const [oldest] = this.#pages.keys();
      if (this.#pages.size > KEPT && oldest !== undefined) this.#pages.delete(oldest);
    }
    return page;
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
