/** Places boxes in columns, from left to right along the arrows, and routes the arrows around them. */

/** @typedef {{ id: string, width: number, height: number }} Size */
/**
 * `label` is how wide its text is, which goes in the gap before the box it points to.
 * @typedef {{ id: string, from: string, to: string, label?: number }} Link
 */
/** @typedef {{ x: number, y: number, width: number, height: number }} Place */
/** @typedef {{ x: number, y: number }} Point */

/**
 * A box, or the gap that an arrow goes through where it passes a column.
 * @typedef {object} Cell
 * @property {number} column
 * @property {number} height
 * @property {number} y Its middle.
 * @property {Cell[]} before
 * @property {Cell[]} after
 */

/** Between columns, and what a label needs around it. */
const COLUMN_GAP = 96;
const AROUND = 64;
const ROW_GAP = 26;
const PASSING = 6;

/**
 * @param {Size[]} boxes
 * @param {Link[]} links
 * @returns {{ width: number, height: number, places: Map<string, Place>, routes: Map<string, Point[]> }}
 */
export function layout(boxes, links) {
  const { columns, turned } = columnsOf(boxes, links);
  /** @type {Map<string, Cell>} */
  const cells = new Map();
  for (const { id, height } of boxes) {
    cells.set(id, { column: columns.get(id) ?? 0, height, y: 0, before: [], after: [] });
  }
  const all = [...cells.values()];
  /** The cells of each link, from left to right. @type {Map<string, Cell[]>} */
  const chains = new Map();
  for (const link of links) {
    const isTurned = turned.has(link.id);
    const left = cells.get(isTurned ? link.to : link.from);
    const right = cells.get(isTurned ? link.from : link.to);
    if (!left || !right || left === right) continue;
    const chain = [left];
    for (let column = left.column + 1; column < right.column; column++) {
      const cell = { column, height: PASSING, y: 0, before: [], after: [] };
      all.push(cell);
      chain.push(cell);
    }
    chain.push(right);
    for (const [at, cell] of chain.slice(1).entries()) {
      const previous = /** @type {Cell} */ (chain[at]);
      previous.after.push(cell);
      cell.before.push(previous);
    }
    chains.set(link.id, chain);
  }
  const height = stack(all);

  /** @type {number[]} */
  const widths = [];
  for (const { id, width } of boxes) {
    const column = columns.get(id) ?? 0;
    widths[column] = Math.max(widths[column] ?? 0, width);
  }
  const gaps = widths.map(() => COLUMN_GAP);
  for (const { id, from, to, label = 0 } of links) {
    const [left, right] = [columns.get(from) ?? 0, columns.get(to) ?? 0];
    const at = turned.has(id) ? right : Math.max(left, right - 1);
    gaps[at] = Math.max(gaps[at] ?? 0, label + AROUND);
  }
  const starts = widths.map((_, at) =>
    widths.slice(0, at).reduce((sum, width, n) => sum + width + (gaps[n] ?? 0), 0),
  );
  const [start, end] = [
    (/** @type {number} */ column) => starts[column] ?? 0,
    (/** @type {number} */ column) => (starts[column] ?? 0) + (widths[column] ?? 0),
  ];

  /** @type {Map<string, Place>} */
  const places = new Map();
  for (const { id, width, height } of boxes) {
    const { column, y } = /** @type {Cell} */ (cells.get(id));
    const x = start(column) + (end(column) - start(column) - width) / 2;
    places.set(id, { x, y: y - height / 2, width, height });
  }

  /** @type {Map<string, Point[]>} */
  const routes = new Map();
  const port = ports(chains);
  for (const { id, from, to } of links) {
    const chain = chains.get(id);
    const isTurned = turned.has(id);
    const left = places.get(isTurned ? to : from);
    const right = places.get(isTurned ? from : to);
    if (!chain || !left || !right) continue;
    const points = [{ x: left.x + left.width, y: port(id, "leaves") }];
    for (const { column, y } of chain.slice(1, -1)) {
      points.push({ x: start(column), y }, { x: end(column), y });
    }
    points.push({ x: right.x, y: port(id, "arrives") });
    routes.set(id, isTurned ? points.reverse() : points);
  }
  const width = end(widths.length - 1);
  return { width: Math.max(width, 0), height, places, routes };
}

/**
 * Each box's column: one past the last box that points to it. An arrow that would close a circle is
 * `turned`, so it goes from right to left.
 * @param {Size[]} boxes
 * @param {Link[]} links
 */
function columnsOf(boxes, links) {
  /** @type {Map<string, Link[]>} */
  const out = new Map(boxes.map(({ id }) => [id, []]));
  for (const link of links) out.get(link.from)?.push(link);
  const entered = new Set(links.map(({ to }) => to));
  const starts = boxes.filter(({ id }) => !entered.has(id));

  /** @type {Set<string>} */
  const turned = new Set();
  /** @type {Set<string>} */
  const open = new Set();
  /** Boxes, each after the ones it points to. @type {string[]} */
  const finished = [];
  const seen = new Set();
  /** @param {string} id */
  const visit = (id) => {
    if (seen.has(id)) return;
    seen.add(id);
    open.add(id);
    for (const link of out.get(id) ?? []) {
      if (open.has(link.to)) turned.add(link.id);
      else visit(link.to);
    }
    open.delete(id);
    finished.push(id);
  };
  for (const { id } of [...starts, ...boxes]) visit(id);

  /** @type {Map<string, number>} */
  const columns = new Map();
  for (const id of finished.toReversed()) {
    const column = columns.get(id) ?? 0;
    columns.set(id, column);
    for (const { id: link, to } of out.get(id) ?? []) {
      if (!turned.has(link)) columns.set(to, Math.max(columns.get(to) ?? 0, column + 1));
    }
  }
  // What nothing points to goes right before what it points to.
  for (const { id } of starts) {
    const next = (out.get(id) ?? []).map(({ to }) => columns.get(to) ?? 1);
    if (next.length > 0) columns.set(id, Math.min(...next) - 1);
  }
  return { columns, turned };
}

/**
 * Orders the cells of each column by what they're connected to, and gives them their `y`.
 * @param {Cell[]} cells
 * @returns {number} The height.
 */
function stack(cells) {
  /** @type {Cell[][]} */
  const columns = [];
  for (const cell of cells) (columns[cell.column] ??= []).push(cell);
  /** @param {Cell[]} others @param {number} otherwise */
  const middle = (others, otherwise) =>
    others.length > 0 ? others.reduce((sum, { y }) => sum + y, 0) / others.length : otherwise;
  /** Puts a column's cells one under the other. @param {Cell[]} column */
  const pack = (column) => {
    let y = 0;
    for (const cell of column) {
      cell.y = y + cell.height / 2;
      y += cell.height + ROW_GAP;
    }
    for (const cell of column) cell.y -= (y - ROW_GAP) / 2;
  };
  for (const column of columns) pack(column);
  for (let pass = 0; pass < 8; pass++) {
    const isForward = pass % 2 === 0;
    for (const column of isForward ? columns : columns.toReversed()) {
      /** @type {Map<Cell, number>} */
      const wanted = new Map();
      for (const cell of column) {
        wanted.set(cell, middle(isForward ? cell.before : cell.after, cell.y));
      }
      column.sort((a, b) => (wanted.get(a) ?? 0) - (wanted.get(b) ?? 0));
      pack(column);
    }
  }
  // Then moves each towards its neighbors, as far as the ones above and below it allow.
  for (let pass = 0; pass < 12; pass++) {
    for (const column of pass % 2 === 0 ? columns : columns.toReversed()) {
      for (const isDown of [true, false]) {
        const order = isDown ? column.toReversed() : column;
        for (const [at, cell] of order.entries()) {
          const wanted = middle([...cell.before, ...cell.after], cell.y);
          const next = order[at - 1];
          const space = next ? (cell.height + next.height) / 2 + ROW_GAP : 0;
          if (isDown && wanted > cell.y) cell.y = next ? Math.min(wanted, next.y - space) : wanted;
          if (!isDown && wanted < cell.y) cell.y = next ? Math.max(wanted, next.y + space) : wanted;
        }
      }
    }
  }
  const top = Math.min(...cells.map(({ y, height }) => y - height / 2));
  for (const cell of cells) cell.y -= top;
  return Math.max(0, ...cells.map(({ y, height }) => y + height / 2));
}

/**
 * Spreads the ends of the links along the sides of their boxes, in the order they go off in.
 * @param {Map<string, Cell[]>} chains
 */
function ports(chains) {
  /** @type {Map<Cell, { key: string, towards: number }[]>[]} */
  const sides = [new Map(), new Map()];
  /** @type {Map<string, number>} */
  const found = new Map();
  for (const [id, chain] of chains) {
    const ends = [
      { cell: chain[0], next: chain[1], key: `${id} leaves` },
      { cell: chain.at(-1), next: chain.at(-2), key: `${id} arrives` },
    ];
    for (const [side, { cell, next, key }] of ends.entries()) {
      if (!cell || !next) continue;
      const used = sides[side]?.get(cell) ?? [];
      used.push({ key, towards: next.y });
      sides[side]?.set(cell, used);
    }
  }
  for (const side of sides) {
    for (const [cell, used] of side) {
      used.sort((a, b) => a.towards - b.towards);
      const step = Math.min(12, (cell.height - 14) / used.length);
      for (const [at, { key }] of used.entries()) {
        found.set(key, cell.y + (at - (used.length - 1) / 2) * step);
      }
    }
  }
  return (/** @type {string} */ id, /** @type {"leaves" | "arrives"} */ end) =>
    found.get(`${id} ${end}`) ?? 0;
}
