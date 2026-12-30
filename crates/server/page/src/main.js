/** The map: what it shows, and what changes that. */

import { describe, draw, words } from "./draw.js";
import { followHead, wiringAfter } from "./read.js";
import { change, changed, picture, stops, wiringAt } from "./wiring.js";

/** @import { Change, Write } from "./wiring.js" */

const STEP_EVERY = 700;

/** @template {HTMLElement} [T=HTMLElement] @param {string} id @returns {T} */
const part = (id) => /** @type {T} */ (document.getElementById(id));

const [map, empty, panel] = [part("map"), part("empty"), part("panel")];
const [details, problem, line] = [part("details"), part("problem"), part("stop")];
const slider = /** @type {HTMLInputElement} */ (part("position"));
const [play, live] = [part("play"), part("live")];

/** @type {Change[]} */
const changes = [];
/** @type {Write[]} */
const writes = [];
/** @type {ReturnType<typeof stops>} */
let all = [];
/** How far the page has read the log. */
let head = 0;
/** The position a replay is at. At the head, there's none. @type {number | undefined} */
let at;
/** The box or arrow that the panel is about. @type {string | undefined} */
let selected;
/** @type {ReturnType<typeof setInterval> | undefined} */
let playing;

/** Which stop that is, from 1. */
const stopAt = () =>
  at === undefined ? all.length : all.filter(({ position }) => position <= Number(at)).length;

let reading = Promise.resolve();
/** Reads what the log has up to `to`. @param {number} to */
const catchUp = (to) => {
  reading = reading.then(async () => {
    if (to <= head) return;
    try {
      for await (const { definitions, writes: written } of wiringAfter(head)) {
        // What came in while this was read is read again the next time.
        const last = changes.at(-1)?.position ?? 0;
        changes.push(...definitions.map(change).filter(({ position }) => position > last));
        for (const { _appended_by: writer, _event: event, first } of written) {
          if (writes.some((write) => write.writer === writer && write.event === event)) continue;
          writes.push({ writer, event, first });
        }
      }
      head = to;
      problem.textContent = "";
    } catch (error) {
      problem.textContent =
        error instanceof TypeError ? "The server can't be reached." : String(error);
    }
    all = stops(changes, writes);
    show();
  });
};

/** Goes to a stop. The last one is the head. @param {number} stop */
function go(stop) {
  at = stop >= all.length ? undefined : all[Math.max(stop, 1) - 1]?.position;
  history.replaceState(null, "", at === undefined ? location.pathname : `#at=${at}`);
  show();
}

function show() {
  const [stop, position] = [stopAt(), at ?? Infinity];
  const here = all[stop - 1];
  slider.max = String(Math.max(1, all.length));
  slider.value = String(stop);
  live.setAttribute("aria-pressed", String(at === undefined));
  play.textContent = playing === undefined ? "Play" : "Pause";
  if (here) line.replaceChildren(`#${here.position} `, ...said(here));
  else line.textContent = "Nothing is defined yet";

  const drawn = picture(wiringAt(changes, position), writes);
  const lit = at === undefined ? new Set() : changed(drawn, here);
  panel.hidden = selected === undefined;
  if (selected !== undefined) details.replaceChildren(...partsOf(selected, drawn, position));
  draw(map, { picture: drawn, position, changed: lit, selected }, choose);
  empty.hidden = map.querySelector(".box") !== null;
}

/** @param {(typeof all)[number]} stop */
function said(stop) {
  if ("writer" in stop) {
    return [html("strong", stop.event), ` first written by ${stop.writer}`];
  }
  return [`${stop.kind} `, html("strong", stop.name), ` ${stop.verb}`];
}

/** @param {string | undefined} id */
function choose(id) {
  selected = id;
  show();
}

/**
 * What the panel says about a box or an arrow.
 * @param {string} id
 * @param {import("./wiring.js").Picture} drawn
 * @param {number} position
 */
function partsOf(id, drawn, position) {
  const arrow = drawn.arrows.find((arrow) => arrow.id === id && arrow.first <= position);
  const box = drawn.boxes.find((box) => box.id === id);
  const { subscription, projection } = wiringAt(changes, position);
  if (!arrow && !box) return [html("p", "It isn't there at this position.")];
  const parts = [];
  if (arrow?.kind !== "delivers") {
    parts.push(html("h2", box ? words(box, position).label : arrow ? describe(arrow) : ""));
  }
  const members = box?.members.filter(({ first }) => first <= position) ?? [];
  if (members.length > 0) parts.push(list(members.map(({ name }) => name)));
  if (box?.kind === "projection") {
    parts.push(html("pre", projection.get(box.label)?.data["definition"] ?? ""));
  }
  const ends = drawn.arrows.filter(({ from, to }) => from === id || to === id);
  const names = new Set((arrow ? [arrow] : ends).flatMap(({ names }) => names));
  for (const name of names) {
    parts.push(html(arrow ? "h2" : "h3", name));
    parts.push(html("pre", subscription.get(name)?.data["query"] ?? ""));
  }
  const written = writes.filter(({ writer, event, first }) => {
    const [from, to] = [drawn.writerOf(writer), drawn.boxOf(event)];
    return first <= position && [from, to, `${from} writes ${to}`].includes(id);
  });
  if (written.length > 0) {
    parts.push(html("h3", "Written"), list(written.map((w) => `${w.event} by ${w.writer}`)));
  }
  return parts;
}

/** An element with text in it, which only ever goes in as text. @param {string} name @param {(Node | string)[]} children */
function html(name, ...children) {
  const element = document.createElement(name);
  element.append(...children);
  return element;
}

/** @param {string[]} items */
const list = (items) => html("ul", ...items.map((item) => html("li", item)));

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
    go(stopAt() + by);
  });
}
live.addEventListener("click", () => {
  stop();
  go(all.length);
});
play.addEventListener("click", () => {
  if (playing !== undefined) {
    stop();
    show();
    return;
  }
  playing = setInterval(() => {
    if (stopAt() + 1 >= all.length) stop();
    go(stopAt() + 1);
  }, STEP_EVERY);
  go(at === undefined ? 1 : stopAt());
});
part("close").addEventListener("click", () => choose(undefined));
addEventListener("resize", show);

/** A link can open the map at a position. */
function recall() {
  const asked = Number(new URLSearchParams(location.hash.slice(1)).get("at"));
  at = asked > 0 ? asked : undefined;
}
addEventListener("hashchange", () => {
  stop();
  recall();
  show();
});
recall();
followHead(catchUp, () => {
  problem.textContent = "The connection was lost. Trying again.";
});
