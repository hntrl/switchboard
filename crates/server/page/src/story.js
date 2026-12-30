/** One key's story: what it was sent, the runs that got it, and what came of them. */

import { svg } from "./draw.js";
import { COLUMNS, select, text } from "./read.js";

/** @import { LogEvent, Row } from "./read.js" */

/**
 * @typedef {object} Story
 * @property {LogEvent[]} events In the order of the log.
 * @property {Row[]} deliveries The latest, oldest first.
 * @property {Map<number, Row>} parked By the position of the event that says so.
 * @property {[LogEvent, LogEvent][]} links A cause, and an event that names it.
 * @property {boolean} isCut There's more than this has.
 */

const DELIVERIES = 20;
const EVENTS = 200;

/**
 * @param {string} subscription
 * @param {string} key
 * @param {string} target
 * @returns {Promise<Story & { target: string }>}
 */
export async function readStory(subscription, key, target) {
  const its = `subscription = ${text(subscription)} AND key = ${text(key)}`;
  const [latest, parkings] = await Promise.all([
    select(
      `SELECT * FROM system.deliveries WHERE ${its} ORDER BY started_at DESC LIMIT ${DELIVERIES}`,
    ),
    select(
      `SELECT ${COLUMNS}, positions, error, attempts FROM system.key.parked WHERE ${its}
       ORDER BY _position DESC LIMIT ${DELIVERIES}`,
    ),
  ]);
  const deliveries = latest.toReversed();
  const parked = new Map(parkings.map((row) => [row["_position"], row]));
  /** @type {Map<number, LogEvent>} */
  const events = new Map();
  /** Adds what isn't there yet, and returns it. @param {Row[]} rows */
  const add = (rows) => {
    const fresh = /** @type {LogEvent[]} */ (rows).filter((row) => !events.has(row._position));
    for (const event of fresh) events.set(event._position, event);
    return fresh;
  };

  add(parkings);
  const positions = [...deliveries, ...parkings].flatMap((row) => row["positions"]);
  const sent = add(
    await having("_position IN", [...new Set(positions)].slice(-EVENTS).map(String)),
  );
  const causes = sent.flatMap((event) => event._in_response_to ?? []);
  add(await having("_id IN", [...new Set(causes)].map(text)));
  // What came of it, and then what came of that.
  for (let latest = sent; latest.length > 0 && events.size < EVENTS;) {
    const first = Math.min(...latest.map(({ _position }) => _position));
    const named = latest.map(({ _id }) => `${text(_id)} = ANY(_in_response_to)`).join(" OR ");
    latest = add(
      await select(
        `SELECT ${COLUMNS} FROM log WHERE _position > ${first} AND (${named}) LIMIT ${EVENTS}`,
      ),
    );
  }

  const found = [...events.values()].sort((a, b) => a._position - b._position);
  const isCut = latest.length === DELIVERIES || positions.length > EVENTS || found.length >= EVENTS;
  return { target, events: found, deliveries, parked, links: await linksOf(found), isCut };
}

/** @param {string} condition @param {string[]} values */
const having = async (condition, values) =>
  values.length === 0
    ? []
    : select(
        `SELECT ${COLUMNS} FROM log WHERE ${condition} (${values.join(", ")}) LIMIT ${EVENTS}`,
      );

/**
 * Two writers can use the same `_id`, and `_in_response_to` doesn't say whose is meant. Such an id
 * links nothing.
 * @param {LogEvent[]} events
 * @returns {Promise<[LogEvent, LogEvent][]>}
 */
async function linksOf(events) {
  const named = new Set(events.flatMap((event) => event._in_response_to ?? []));
  /** @type {Map<string, LogEvent[]>} */
  const byId = new Map();
  const holders = /** @type {LogEvent[]} */ (await having("_id IN", [...named].map(text)));
  for (const event of holders) byId.set(event._id, [...(byId.get(event._id) ?? []), event]);
  /** @type {[LogEvent, LogEvent][]} */
  const links = [];
  for (const event of events) {
    for (const id of event._in_response_to ?? []) {
      const [cause, ...others] = byId.get(id) ?? [];
      const known = events.find(({ _position }) => _position === cause?._position);
      if (known && others.length === 0) links.push([known, event]);
    }
  }
  return links;
}

/**
 * A row of the story. Those of a delivery are where its bar starts, and where it ends.
 * @typedef {object} Moment
 * @property {number} at
 * @property {string} lane
 * @property {LogEvent} [event]
 * @property {number} [run] Which delivery it's about.
 * @property {string} title
 * @property {string} [error]
 * @property {string} time
 */

/** What an `outcome` means. @type {Record<string, string>} */
const OUTCOMES = {
  done: "Run ended",
  failed: "Failed",
  released: "Given back",
  expired: "Timed out",
  dropped: "Subscription dropped",
};

/**
 * @param {Story & { target: string }} story
 * @returns {Moment[]}
 */
export function momentsOf({ events, deliveries, parked, target }) {
  /** @type {Moment[]} */
  const moments = events.map((event) => {
    const { _recorded_at: time, _appended_by: lane } = event;
    const parking = parked.get(event._position);
    if (!parking) return { at: instant(time), time, lane, event, title: event._event };
    const title = `Parked after ${parking["attempts"]} attempts`;
    return {
      at: instant(time),
      time,
      lane,
      event,
      title,
      error: parking["error"] ?? "No error given",
    };
  });
  /** @param {number} run @param {string} time @param {string} title @param {string} [error] */
  const add = (run, time, title, error) =>
    moments.push({ at: instant(time), time, lane: target, run, title, ...(error && { error }) });
  for (const [run, delivery] of deliveries.entries()) {
    const { attempt, started_at, acked_at, ended_at, outcome, error } = delivery;
    add(run, started_at, attempt > 1 ? `Delivered, attempt ${attempt}` : "Delivered");
    if (acked_at && acked_at !== ended_at) add(run, acked_at, "Run started");
    if (ended_at)
      add(run, ended_at, OUTCOMES[outcome] ?? outcome, isBad(outcome) ? (error ?? " ") : "");
  }
  // The rows of events keep the order of the log where the times are the same.
  return moments.sort((a, b) => a.at - b.at);
}

/** @param {string} outcome */
const isBad = (outcome) => outcome === "failed" || outcome === "expired";

/**
 * Milliseconds, with the microseconds that `Date` leaves out.
 * @param {string} time
 */
export function instant(time) {
  const [, micros = ""] = /\.\d{3}(\d{1,3})/.exec(time) ?? [];
  return Date.parse(time) + Number(`0.${micros || 0}`);
}

/** @param {string} time */
export function clock(time) {
  const date = new Date(time);
  const isToday = date.toDateString() === new Date().toDateString();
  return isToday ? date.toLocaleTimeString() : date.toLocaleString();
}

const LANES = ["#0c47c9", "#eb5500", "#0f1830", "#0a7d6c", "#8a4fc7", "#6c7fa6"];
const LANE = 26;

/**
 * An HTML element with its attributes and what's in it.
 * @param {string} name
 * @param {Record<string, string>} [attributes]
 * @param {(Node | string)[]} children
 */
export function html(name, attributes = {}, ...children) {
  const element = document.createElement(name);
  for (const [key, value] of Object.entries(attributes)) element.setAttribute(key, value);
  element.append(...children);
  return element;
}

/**
 * @param {HTMLElement} host
 * @param {Story & { target: string }} story
 * @param {number} position What's later is faint.
 * @param {(position: number) => void} go
 */
export function drawStory(host, story, position, go) {
  const moments = momentsOf(story);
  if (moments.length === 0) {
    host.replaceChildren(html("p", {}, "Nothing was delivered in the last 7 days."));
    return;
  }
  const lanes = [...new Set(moments.map(({ lane }) => lane))];
  const color = (/** @type {string} */ lane) => LANES[lanes.indexOf(lane) % LANES.length] ?? "";
  const x = (/** @type {string} */ lane) => LANE / 2 + lanes.indexOf(lane) * LANE;
  const now = story.events.find((event) => event._position === position);
  const limit = story.events.find((event) => event._position > position);
  const isLater = (/** @type {Moment} */ { at, event }) =>
    event ? event._position > position : limit !== undefined && at >= instant(limit._recorded_at);

  const legend = html("ul", { class: "lanes" });
  for (const lane of lanes) {
    const dot = svg(
      "svg",
      { width: 12, height: 12 },
      svg("circle", { cx: 6, cy: 6, r: 5, fill: color(lane) }),
    );
    legend.append(html("li", {}, dot, lane));
  }
  const list = html("ol", { class: "moments" });
  list.style.paddingLeft = `${lanes.length * LANE + 8}px`;
  const rows = moments.map((moment) => {
    const { event, title, error, time } = moment;
    const classes = [
      error && "bad",
      isLater(moment) && "later",
      event && event === now && "here",
      !event && "run",
    ];
    const row = html("li", { class: classes.filter(Boolean).join(" ") });
    const name = html(event ? "button" : "span", { class: "title" }, title);
    if (event) name.addEventListener("click", () => go(event._position));
    row.append(
      name,
      html("span", { class: "when" }, event ? `#${event._position} ` : "", clock(time)),
    );
    if (error?.trim()) row.append(html("p", { class: "error" }, error));
    return row;
  });
  list.append(...rows);
  const note = story.isCut ? [html("p", { class: "aside" }, "Only the latest part is here.")] : [];
  host.replaceChildren(legend, list, ...note);

  // The rows are as tall as their text, so the lines are drawn once they're in place.
  const y = (/** @type {number} */ at) => (rows[at]?.offsetTop ?? 0) + 14;
  const drawing = svg("svg", {
    class: "lines",
    width: lanes.length * LANE,
    height: list.offsetHeight,
    "aria-hidden": "true",
  });
  /** Where each bar ends, for those side by side in a lane. @type {number[]} */
  const slots = [];
  for (const [run, { outcome }] of story.deliveries.entries()) {
    const own = moments.flatMap((moment, at) => (moment.run === run ? [at] : []));
    const [first = 0, last = first] = [own[0], own.at(-1)];
    const end = outcome === null ? list.offsetHeight : y(last);
    const slot = slots.findIndex((free) => free < y(first));
    const at = slot === -1 ? slots.length : slot;
    slots[at] = end;
    drawing.append(
      svg("rect", {
        class: isBad(outcome) ? "bar bad" : "bar",
        x: x(story.target) - 5 + at * 5,
        y: y(first) - 5,
        width: 10,
        height: Math.max(10, end - y(first) + 10),
        rx: 5,
        fill: color(story.target),
      }),
    );
  }
  const place = new Map(moments.flatMap(({ event }, at) => (event ? [[event, at]] : [])));
  for (const [cause, event] of story.links) {
    const [from, to] = [y(place.get(cause) ?? 0), y(place.get(event) ?? 0)];
    const [left, right] = [x(cause._appended_by), x(event._appended_by)];
    // In one lane it bends, so that it doesn't run through what's between them.
    const bend = left === right ? LANE / 2 : 0;
    const middle = (from + to) / 2;
    const d = `M${left} ${from}C${left - bend} ${middle} ${right - bend} ${middle} ${right} ${to}`;
    drawing.append(svg("path", { class: "link", d }));
  }
  for (const [at, { event, lane, error }] of moments.entries()) {
    if (!event) continue;
    const fill = error ? "#c0152f" : color(lane);
    drawing.append(svg("circle", { class: "dot", cx: x(lane), cy: y(at), r: 6, fill }));
  }
  list.append(drawing);
}
