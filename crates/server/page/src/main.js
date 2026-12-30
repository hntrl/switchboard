/** The map: what it shows, and what changes that. */

import { describe, draw, words } from "./draw.js";
import { Log, followHead, select, text, wiringAfter } from "./read.js";
import { clock, drawStory, html, readStory } from "./story.js";
import { change, picture, touched, wiringAt } from "./wiring.js";

/** @import { LogEvent, Row } from "./read.js" */
/** @import { Change, Picture, Write } from "./wiring.js" */

/**
 * What the panel is about: a box or an arrow of the map by its id, a subscription and maybe one of
 * its keys, or the event at the position.
 * @typedef {{ id: string } | { subscription: string, key?: string } | { event: true }} Choice
 */

/** How often what changes without an event is read again: leases, workers and what's waiting. */
const NOW_EVERY = 5000;
const STEP_EVERY = 700;

/** @template {HTMLElement} [T=HTMLElement] @param {string} id @returns {T} */
const part = (id) => /** @type {T} */ (document.getElementById(id));

const [map, empty, panel] = [part("map"), part("empty"), part("panel")];
const [details, problem] = [part("details"), part("problem")];
const slider = /** @type {HTMLInputElement} */ (part("position"));
const line = /** @type {HTMLButtonElement} */ (part("event"));
const [play, live] = [part("play"), part("live")];

const log = new Log();
/** @type {Change[]} */
const changes = [];
/** @type {Write[]} */
const writes = [];
/** How far the page has read. */
let head = 0;
let position = 0;
let isLive = true;
/** @type {Choice | undefined} */
let choice;
/** The event at the position, once it's read. @type {{ event: LogEvent, data: Row, deliveries: Row[] } | undefined} */
let here;
/** Targets and parked keys as they are now. @type {{ targets: Row[], parked: Row[] }} */
let now = { targets: [], parked: [] };
/** @type {ReturnType<typeof setInterval> | undefined} */
let playing;

/** Runs `work`, and says so when it fails. @param {() => Promise<void>} work */
async function attempt(work) {
  try {
    await work();
    problem.textContent = "";
  } catch (error) {
    problem.textContent =
      error instanceof TypeError ? "The server can't be reached." : String(error);
  }
}

let reading = Promise.resolve();
/** Reads what the log has up to `to`. @param {number} to */
const catchUp = (to) => {
  reading = reading.then(() =>
    attempt(async () => {
      if (to <= head) return;
      const [found, written] = await Promise.all([
        wiringAfter(head),
        select(
          `SELECT _appended_by, _event, min(_position) AS first FROM log
           WHERE _position > ${head} AND _event NOT LIKE 'system.%' GROUP BY _appended_by, _event`,
        ),
      ]);
      for (const row of found.map(change)) {
        // An event that came in while this was read is read again the next time.
        if (row.position > (changes.at(-1)?.position ?? 0)) changes.push(row);
      }
      for (const { _appended_by: writer, _event: event, first } of written) {
        if (writes.some((write) => write.writer === writer && write.event === event)) continue;
        writes.push({ writer, event, first });
      }
      head = to;
      slider.max = String(Math.max(1, head));
      if (isLive) await move(head);
      else if (here) show();
      else await move(position);
      await refresh();
    }),
  );
};

/** Reads what only the present has. */
async function refresh() {
  const [targets, parked] = await Promise.all([
    select("SELECT name, workers_online, backlog FROM system.targets"),
    select("SELECT subscription, key FROM system.keys WHERE status = 'parked'"),
  ]);
  now = { targets, parked };
  show();
  if (isLive && choice && !details.contains(document.activeElement)) await showPanel();
}

let moves = 0;
/** Goes to a position, and reads its event. @param {number} to */
async function move(to) {
  position = Math.max(Math.min(to, head), Math.min(1, head));
  slider.value = String(position);
  here = undefined;
  const turn = ++moves;
  show();
  if (position === 0) return;
  const [event, [row], deliveries] = await Promise.all([
    log.at(position),
    select(`SELECT data FROM log WHERE _position = ${position}`),
    select(`SELECT subscription, key FROM system.deliveries WHERE ${position} = ANY(positions)`),
  ]);
  if (turn !== moves || !event) return;
  here = { event, data: row?.["data"] ?? {}, deliveries };
  show();
  if (choice) await showPanel();
}

/** @param {number} to */
const go = (to) => {
  isLive = to >= head;
  void attempt(() => move(to));
};

/** @type {ReturnType<typeof setTimeout> | undefined} */
let remembering;
/** Puts what's shown in the address, so that a link opens the same. */
function remember() {
  const hash = new URLSearchParams();
  if (!isLive) hash.set("at", String(position));
  if (choice && "subscription" in choice) {
    hash.set("subscription", choice.subscription);
    if (choice.key !== undefined) hash.set("key", choice.key);
  }
  history.replaceState(null, "", hash.size > 0 ? `#${hash}` : location.pathname);
}

function show() {
  live.setAttribute("aria-pressed", String(isLive));
  play.textContent = playing === undefined ? "Play" : "Pause";
  clearTimeout(remembering);
  remembering = setTimeout(remember, 300);

  line.disabled = !here;
  if (here) {
    const { _event, _appended_by, _recorded_at } = here.event;
    const by = `by ${_appended_by}, ${clock(_recorded_at)}`;
    line.replaceChildren(`#${position} `, html("strong", {}, _event), " ", html("span", {}, by));
  } else line.textContent = position === 0 ? "No events yet" : `#${position}`;

  const drawn = drawing();
  const delivered = here?.deliveries.map((row) => row["subscription"]) ?? [];
  draw(
    map,
    {
      picture: drawn,
      position,
      touched: here ? touched(drawn, here.event, here.data, delivered) : new Set(),
      selected: selected(drawn),
      // The present says nothing about the past, so a replay leaves it out.
      notes: isLive ? notes() : new Map(),
      stuck: new Set(isLive ? now.parked.map((row) => row["subscription"]) : []),
    },
    (id) => {
      const names = drawn.arrows.find((arrow) => arrow.id === id)?.names ?? [];
      const [name] = names;
      choose(names.length === 1 && name !== undefined ? { subscription: name } : { id });
    },
  );
  empty.hidden = map.querySelector(".box") !== null;
  empty.textContent = head === 0 ? "The log is empty." : "Nothing is connected here yet.";
}

/** @returns {Picture} */
const drawing = () => picture(wiringAt(changes, position), writes);

/** @param {Picture} drawn */
function selected(drawn) {
  if (!choice || "event" in choice) return undefined;
  if ("id" in choice) return choice.id;
  const { subscription } = choice;
  return drawn.arrows.find(({ names }) => names.includes(subscription))?.id;
}

function notes() {
  return new Map(
    now.targets.flatMap(({ name, workers_online, backlog }) => {
      if (backlog === 0) return [];
      const isBad = workers_online === 0;
      const text = `${backlog} waiting${isBad ? ", no worker" : ""}`;
      return [[`target ${name}`, { text, isBad }]];
    }),
  );
}

/** @param {Choice | undefined} next */
function choose(next) {
  choice = next;
  show();
  void attempt(showPanel);
}

let panels = 0;
async function showPanel() {
  const turn = ++panels;
  const wasHidden = panel.hidden;
  panel.hidden = !choice;
  if (wasHidden !== panel.hidden) show();
  if (!choice) return;
  const content = await contentOf(choice);
  if (turn !== panels) return;
  details.replaceChildren(...content.parts);
  content.placed?.();
}

/** @typedef {{ parts: Node[], placed?: () => void }} Content */

/** @param {Choice} choice @returns {Promise<Content>} */
async function contentOf(choice) {
  if ("event" in choice) return { parts: eventParts() };
  if ("subscription" in choice) return subscriptionContent(choice);
  const drawn = drawing();
  const wiring = wiringAt(changes, position);
  const arrow = drawn.arrows.find(({ id }) => id === choice.id);
  if (arrow) {
    const title = arrow.names.length > 0 ? "Subscriptions" : describe(arrow);
    const wrote = writes
      .filter(
        ({ writer, event }) =>
          `${drawn.writerOf(writer)} writes ${drawn.boxOf(event)}` === arrow.id,
      )
      .filter(({ first }) => first <= position);
    const parts = [heading(title), subscriptionList(arrow.names)];
    if (arrow.kind === "writes") parts.push(firstWrites(wrote));
    return { parts };
  }
  const box = drawn.boxes.find(({ id }) => id === choice.id);
  if (!box) return { parts: [aside("It isn't there at this position.")] };
  const members = box.members.filter(({ first }) => first <= position);
  const parts = [heading(words(box, position).label)];
  if (members.length > 0) {
    parts.push(
      html("ul", { class: "choices" }, ...members.map(({ name }) => html("li", {}, name))),
    );
  }
  if (box.kind === "projection") {
    const definition = wiring.projection.get(box.label);
    parts.push(html("pre", {}, definition?.data["definition"] ?? ""));
    const [row] = await select(
      `SELECT status, lag, error FROM system.projections WHERE name = ${text(box.label)}`,
    );
    if (row) parts.push(subheading("Now"), html("p", {}, stateOf(row)));
  }
  if (box.kind === "target") {
    const row = now.targets.find(({ name }) => name === box.label);
    if (row) {
      const workers = row["workers_online"] === 1 ? "1 worker" : `${row["workers_online"]} workers`;
      parts.push(subheading("Now"), html("p", {}, `${workers} online, ${row["backlog"]} waiting`));
    }
  }
  const names = drawn.arrows
    .filter(({ from, to }) => from === box.id || to === box.id)
    .flatMap(({ names }) => names);
  if (names.length > 0) parts.push(subheading("Subscriptions"), subscriptionList(names));
  const wrote = writes.filter(
    ({ writer, event, first }) =>
      first <= position && (drawn.writerOf(writer) === box.id || drawn.boxOf(event) === box.id),
  );
  if (wrote.length > 0) parts.push(subheading("Written"), firstWrites(wrote));
  return { parts };
}

/** @param {Row} row */
const stateOf = ({ status, lag, error }) =>
  [status, lag > 0 && `${lag} behind`, error].filter(Boolean).join(", ");

/** @param {string} title */
const heading = (title) => html("h2", {}, title);
/** @param {string} title */
const subheading = (title) => html("h3", {}, title);
/** @param {string} words */
const aside = (words) => html("p", { class: "aside" }, words);

/**
 * @param {string} label
 * @param {string} note
 * @param {() => void} press
 * @param {{ isBad?: boolean, isPressed?: boolean }} [state]
 */
function choiceItem(label, note, press, { isBad = false, isPressed = false } = {}) {
  const attributes = { type: "button", "aria-pressed": String(isPressed) };
  const side = html("span", isBad ? { class: "bad" } : {}, note);
  const button = html("button", attributes, label, side);
  button.addEventListener("click", press);
  return html("li", {}, button);
}

/** @param {string[]} names */
const subscriptionList = (names) =>
  html(
    "ul",
    { class: "choices" },
    ...[...new Set(names)].map((subscription) =>
      choiceItem(subscription, "", () => choose({ subscription })),
    ),
  );

/** @param {Write[]} wrote */
const firstWrites = (wrote) =>
  html(
    "ul",
    { class: "choices" },
    ...wrote.map(({ writer, event, first }) =>
      choiceItem(`${event} by ${writer}`, `first #${first}`, () => go(first)),
    ),
  );

function eventParts() {
  if (!here) return [];
  const { event, data, deliveries } = here;
  const parts = [
    heading(event._event),
    aside(`#${event._position} by ${event._appended_by}, ${clock(event._recorded_at)}`),
    html("pre", {}, JSON.stringify(data, null, 2)),
  ];
  if (deliveries.length > 0) {
    const items = deliveries.map(({ subscription, key }) =>
      choiceItem(subscription, key, () => choose({ subscription, key })),
    );
    parts.push(subheading("Delivered by"), html("ul", { class: "choices" }, ...items));
  }
  return parts;
}

/**
 * @param {{ subscription: string, key?: string }} choice
 * @returns {Promise<Content>}
 */
async function subscriptionContent({ subscription, key }) {
  const definition = wiringAt(changes, position).subscription.get(subscription);
  const parts = [heading(subscription)];
  if (!definition) {
    parts.push(aside("It isn't there at this position."));
    return { parts };
  }
  const { query, deliver_to } = definition.data;
  parts.push(html("pre", {}, query));
  const keys = await select(
    `SELECT key, status, lag FROM system.keys WHERE subscription = ${text(subscription)}
     ORDER BY position DESC LIMIT 100`,
  );
  const [only] = keys;
  const chosen = key ?? (keys.length === 1 ? only?.["key"] : undefined);
  if (chosen === undefined || keys.length > 1) {
    parts.push(subheading("Keys, as they are now"));
    const items = keys.map((row) =>
      choiceItem(
        nameOf(row["key"]),
        row["lag"] > 0 ? `${row["status"]}, ${row["lag"]} waiting` : row["status"],
        () => choose({ subscription, key: row["key"] }),
        { isBad: row["status"] === "parked", isPressed: row["key"] === chosen },
      ),
    );
    if (items.length > 0) parts.push(html("ul", { class: "choices" }, ...items));
    else parts.push(aside("Nothing has matched yet."));
    if (keys.length === 100) parts.push(aside("Only the latest 100 are here."));
  }
  if (chosen === undefined) return { parts };
  const story = await readStory(subscription, chosen, deliver_to);
  const place = html("div");
  parts.push(subheading(chosen === "" ? "What happened" : `What happened for ${chosen}`), place);
  return { parts, placed: () => drawStory(place, story, position, go) };
}

/** @param {string} key */
const nameOf = (key) => key || "(no key)";

const stop = () => {
  clearInterval(playing);
  playing = undefined;
};

slider.addEventListener("input", () => {
  stop();
  go(Number(slider.value));
});
for (const [id, by] of /** @type {const} */ ([
  ["back", -1],
  ["on", 1],
])) {
  part(id).addEventListener("click", () => {
    stop();
    go(position + by);
  });
}
live.addEventListener("click", () => {
  stop();
  go(head);
});
play.addEventListener("click", () => {
  if (playing !== undefined) {
    stop();
    show();
    return;
  }
  playing = setInterval(() => {
    if (position + 1 >= head) stop();
    go(position + 1);
  }, STEP_EVERY);
  go(position >= head ? 1 : position);
});
line.addEventListener("click", () => choose({ event: true }));
part("close").addEventListener("click", () => choose(undefined));
addEventListener("resize", show);
setInterval(() => {
  if (isLive && !document.hidden) void attempt(refresh);
}, NOW_EVERY);

/** Takes what to show from the address. */
function recall() {
  const asked = new URLSearchParams(location.hash.slice(1));
  const [at, subscription, key] = ["at", "subscription", "key"].map((name) => asked.get(name));
  isLive = !at;
  if (at) position = Number(at) || 1;
  choice = subscription ? { subscription, ...(key != null && { key }) } : undefined;
}
addEventListener("hashchange", () => {
  stop();
  recall();
  go(isLive ? head : position);
  void attempt(showPanel);
});
recall();
followHead(catchUp, () => {
  problem.textContent = "The connection was lost. Trying again.";
});
