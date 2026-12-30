/** Draws the map. */

import { layout } from "./layout.js";

/** @import { Arrow, Box, Picture } from "./wiring.js" */
/** @import { Point } from "./layout.js" */

const SVG = "http://www.w3.org/2000/svg";
const MARGIN = 24;
/** Smaller than this, the map scrolls instead. */
const SMALLEST = 0.7;
const LONGEST = 40;

/**
 * An element with its attributes and what's in it. Text only ever goes in as text.
 * @param {string} name
 * @param {Record<string, string | number>} [attributes]
 * @param {(Node | string)[]} children
 */
export function svg(name, attributes = {}, ...children) {
  const element = document.createElementNS(SVG, name);
  for (const [key, value] of Object.entries(attributes)) element.setAttribute(key, String(value));
  element.append(...children);
  return element;
}

/** @param {string} text */
const short = (text) =>
  text.length <= LONGEST
    ? text
    : `${text.slice(0, LONGEST / 2 - 1)}…${text.slice(1 - LONGEST / 2)}`;

/**
 * What a box says. With many things in it, it says how many of them there were at `position`.
 * @param {Box} box
 * @param {number} position
 */
export function words({ kind, label, detail, members, quiet, isRest }, position) {
  const count = members.filter(({ first }) => first <= position).length;
  const types = count === 1 ? "1 type" : `${count} types`;
  if (kind === "writer" && members.length > 0) return { label: `${count} writers`, detail: "" };
  if (quiet && members.length > 0) return { label: `${types} nothing reads`, detail: "" };
  if (isRest) return { label, detail: `${count} other${count === 1 ? "" : "s"}` };
  if (members.length > 0) return { label, detail: types };
  return { label, detail: detail ?? "" };
}

let measuring = /** @type {CanvasRenderingContext2D | null} */ (null);

/** @param {string} text @param {string} font */
function widthOf(text, font) {
  measuring ??= document.createElement("canvas").getContext("2d");
  if (!measuring) return text.length * 8;
  measuring.font = font;
  return measuring.measureText(text).width;
}

/**
 * Curves through `points`, level at each one.
 * @param {Point[]} points
 */
function curve(points) {
  return points
    .map(({ x, y }, at) => {
      const from = points[at - 1];
      if (!from) return `M${x} ${y}`;
      const bend = (x - from.x) / 2;
      return `C${from.x + bend} ${from.y} ${x - bend} ${y} ${x} ${y}`;
    })
    .join("");
}

/**
 * @typedef {object} Shown
 * @property {Picture} picture
 * @property {number} position
 * @property {Set<string>} touched What the event at `position` touched.
 * @property {string | undefined} selected A box or an arrow.
 * @property {Map<string, { text: string, isBad: boolean }>} notes What's said under a box, now.
 * @property {Set<string>} stuck Subscriptions with a parked key, now.
 */

/**
 * @param {Element} host
 * @param {Shown} shown
 * @param {(id: string) => void} choose
 */
export function draw(host, { picture, position, touched, selected, notes, stuck }, choose) {
  const style = getComputedStyle(host);
  const sizes = picture.boxes.map((box) => {
    const { label, detail } = words(box, Infinity);
    const wide = Math.max(
      widthOf(short(label), `600 15px ${style.fontFamily}`),
      widthOf(detail, `13px ${style.fontFamily}`),
    );
    // A target has room for its note, so that nothing moves when it gets one.
    const least = box.kind === "target" ? 190 : 96;
    return { id: box.id, width: Math.max(least, wide + 34), height: detail ? 56 : 44 };
  });
  /** What each arrow says. A subscription with several arrows is named on one of them. */
  const labels = new Map();
  /** @type {Set<string>} */
  const named = new Set();
  for (const { id, names } of picture.arrows) {
    const fresh = names.filter((name) => !named.has(name));
    for (const name of fresh) named.add(name);
    if (fresh.length === 1) labels.set(id, short(fresh[0] ?? ""));
    if (fresh.length > 1) labels.set(id, `${fresh.length} subscriptions`);
  }
  const links = picture.arrows.map((arrow) => {
    const label = labels.get(arrow.id);
    return { ...arrow, label: label ? widthOf(label, `14px ${style.fontFamily}`) : 0 };
  });
  const { width, height, places, routes } = layout(sizes, links);

  const arrows = picture.arrows.filter(({ first }) => first <= position);
  const used = new Set(arrows.flatMap(({ from, to }) => [from, to]));
  const boxes = picture.boxes.filter(({ id, kind }) => kind === "target" || used.has(id));

  /** @param {string} id @param {string} classes @param {string} title */
  const thing = (id, classes, title) => {
    const marks = [touched.has(id) && "touched", selected === id && "selected"].filter(Boolean);
    const group = svg("g", {
      class: [classes, ...marks].join(" "),
      "data-id": id,
      tabindex: 0,
      role: "button",
      "aria-label": title,
    });
    group.addEventListener("click", () => choose(id));
    group.addEventListener("keydown", (event) => {
      const { key } = /** @type {KeyboardEvent} */ (event);
      if (key === "Enter" || key === " ") {
        event.preventDefault();
        choose(id);
      }
    });
    return group;
  };

  const lines = arrows.map((arrow) => {
    const points = routes.get(arrow.id) ?? [];
    const isStuck = arrow.names.some((name) => stuck.has(name));
    const group = thing(arrow.id, `arrow ${arrow.kind}${isStuck ? " stuck" : ""}`, describe(arrow));
    const d = curve(points);
    group.append(
      svg("path", { class: "hit", d }),
      svg("path", { class: "line", d, "marker-end": "url(#head)" }),
    );
    const label = labels.get(arrow.id);
    const [from, to] = [points.at(-2), points.at(-1)];
    if (label && from && to) {
      const at = { x: (from.x + to.x) / 2, y: (from.y + to.y) / 2 };
      group.append(svg("text", { ...at, dy: 5, "text-anchor": "middle" }, label));
    }
    return group;
  });

  const shapes = boxes.map((box) => {
    const place = places.get(box.id);
    if (!place) return svg("g");
    const { x, y, width, height } = place;
    const said = words(box, position);
    const note = notes.get(box.id);
    const group = thing(box.id, `box ${box.kind}${box.quiet ? " quiet" : ""}`, said.label);
    const rx = box.kind === "writer" ? height / 2 : 4;
    group.append(svg("rect", { x, y, width, height, rx }));
    const middle = x + width / 2;
    const isTall = height > 44;
    group.append(
      svg(
        "text",
        { x: middle, y: y + (isTall ? 24 : 27), "text-anchor": "middle" },
        short(said.label),
      ),
    );
    if (isTall) {
      const line = svg("text", { class: "detail", x: middle, y: y + 43, "text-anchor": "middle" });
      line.append(said.detail);
      if (note) line.append(svg("tspan", { class: note.isBad ? "bad" : "note", dx: 8 }, note.text));
      group.append(line);
    }
    group.append(svg("title", {}, box.label));
    return group;
  });

  const full = { width: width + 2 * MARGIN, height: height + 2 * MARGIN };
  const scale = Math.max(
    SMALLEST,
    Math.min(1.25, host.clientWidth / full.width, host.clientHeight / full.height),
  );
  const drawing = svg("svg", {
    viewBox: `${-MARGIN} ${-MARGIN} ${full.width} ${full.height}`,
    width: Math.floor(full.width * scale),
    height: Math.floor(full.height * scale),
    role: "group",
    "aria-label": "Map",
  });
  const head = svg("marker", {
    id: "head",
    viewBox: "0 0 10 10",
    refX: 9,
    refY: 5,
    markerWidth: 9,
    markerHeight: 9,
    markerUnits: "userSpaceOnUse",
    orient: "auto",
  });
  head.append(svg("path", { d: "M0 0L10 5L0 10z", fill: "context-stroke" }));
  drawing.append(svg("defs", {}, head), ...lines, ...shapes);
  const focused = document.activeElement?.getAttribute("data-id");
  host.replaceChildren(drawing);
  if (focused) {
    const again = drawing.querySelector(`[data-id="${CSS.escape(focused)}"]`);
    if (again instanceof SVGElement) again.focus({ preventScroll: true });
  }
}

/** @param {Arrow} arrow */
export function describe({ kind, names, from, to }) {
  const name = (/** @type {string} */ id) => id.slice(id.indexOf(" ") + 1);
  if (kind === "delivers") return `${names.join(", ")}: ${name(from)} to ${name(to)}`;
  return `${name(kind === "writes" ? from : to)} ${kind} ${name(kind === "writes" ? to : from)}`;
}
