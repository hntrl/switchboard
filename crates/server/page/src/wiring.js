/** Works out what to draw: which boxes there are at a position, and the arrows between them. */

/** @import { LogEvent, Row } from "./read.js" */

/**
 * @typedef {"subscription" | "projection" | "target"} Kind
 */

/**
 * Something that was created, altered or dropped.
 * @typedef {object} Change
 * @property {number} position
 * @property {Kind} kind
 * @property {boolean} dropped
 * @property {string} name
 * @property {Row} data
 * @property {string[]} sources
 */

/**
 * That `writer` wrote `event`, first at position `first`.
 * @typedef {{ writer: string, event: string, first: number }} Write
 */

/**
 * @typedef {object} Box
 * @property {string} id
 * @property {"writer" | "event" | "schedule" | "target" | "projection"} kind
 * @property {string} label
 * @property {{ name: string, first: number }[]} members What it stands for, if that's several things.
 * @property {string} [detail]
 * @property {boolean} [quiet] Nothing reads it.
 * @property {boolean} [isRest] Other boxes have some of its types.
 */

/**
 * @typedef {object} Arrow
 * @property {string} id
 * @property {string} from
 * @property {string} to
 * @property {"delivers" | "writes" | "reads"} kind
 * @property {string[]} names The subscriptions it stands for.
 * @property {number} first Where it was first seen, for one that `writes`.
 */

/** @typedef {{ boxes: Box[], arrows: Arrow[], boxOf(event: string): string, writerOf(name: string): string }} Picture */

/** More boxes than this that would have the same arrows are drawn as one. */
const ALIKE = 3;

/**
 * @param {Row} row
 * @returns {Change}
 */
export function change({ _position, _event, data, sources }) {
  const kind = /** @type {Kind} */ (_event.split(".")[1]);
  const dropped = _event.endsWith(".dropped");
  return { position: _position, kind, dropped, name: data.name, data, sources: sources ?? [] };
}

/**
 * What there was at `position`, by kind and name.
 * @param {Change[]} changes In the order of the log.
 * @param {number} position
 */
export function wiringAt(changes, position) {
  /** @type {Record<Kind, Map<string, Change>>} */
  const live = { subscription: new Map(), projection: new Map(), target: new Map() };
  for (const change of changes) {
    if (change.position > position) break;
    if (change.dropped) live[change.kind].delete(change.name);
    else live[change.kind].set(change.name, change);
  }
  return live;
}

/** @param {string} source */
const isPrefix = (source) => source.endsWith(".*");

/**
 * Whether `prefix`, such as `github.*`, covers an event type or a longer prefix.
 * @param {string} prefix
 * @param {string} name
 */
const covers = (prefix, name) => name.startsWith(prefix.slice(0, -1));

/**
 * The boxes and arrows for a wiring. It has every write there ever was, so that boxes stay where
 * they are during a replay: whoever draws it leaves out what hadn't been seen yet.
 * @param {ReturnType<typeof wiringAt>} wiring
 * @param {Write[]} writes
 * @returns {Picture}
 */
export function picture({ subscription, projection, target }, writes) {
  /** @type {Map<string, Box>} */
  const boxes = new Map();
  /** @type {Map<string, Arrow>} */
  const arrows = new Map();
  /** @param {Omit<Box, "members">} box */
  const add = (box) => {
    const known = boxes.get(box.id) ?? { ...box, members: [] };
    boxes.set(box.id, known);
    return known;
  };
  /** @param {string} from @param {string} to @param {Arrow["kind"]} kind @param {number} first */
  const connect = (from, to, kind, first = 0) => {
    const id = `${from} ${kind} ${to}`;
    const arrow = arrows.get(id) ?? { id, from, to, kind, names: [], first };
    arrow.first = Math.min(arrow.first, first);
    arrows.set(id, arrow);
    return arrow;
  };

  const readers = [
    ...[...subscription.values()].map((change) => ({ change, to: change.data["deliver_to"] })),
    ...[...projection.values()].map((change) => ({ change, to: undefined })),
  ];
  /** @type {Set<string>} */
  const named = new Set();
  /** @type {Set<string>} */
  const prefixes = new Set();
  for (const source of readers.flatMap(({ change }) => change.sources)) {
    if (source.startsWith("CRON(") || !source.includes(".")) continue;
    if (isPrefix(source)) prefixes.add(source);
    else named.add(eventOf(source));
  }

  const longestFirst = [...prefixes].sort((a, b) => b.length - a.length);
  /** @param {string} event */
  const boxOf = (event) => {
    if (named.has(event)) return `event ${event}`;
    const prefix = longestFirst.find((prefix) => covers(prefix, event));
    return `event ${prefix ?? unread.get(event) ?? event}`;
  };
  /** @param {string} name */
  const writerOf = (name) => (target.has(name) ? `target ${name}` : `writer ${name}`);

  // Types that nothing reads, by the box they share.
  const unread = shared(
    writes.filter(({ event }) => !named.has(event) && !longestFirst.some((p) => covers(p, event))),
    ({ event }) => event,
    ({ writer }) => writerOf(writer),
  );

  for (const [name, { data }] of target) {
    add({ id: `target ${name}`, kind: "target", label: name, detail: data["type"] });
  }
  for (const name of projection.keys()) {
    add({ id: `projection ${name}`, kind: "projection", label: name, detail: "projection" });
  }
  for (const event of named) add({ id: `event ${event}`, kind: "event", label: event });
  for (const { event, first } of writes) {
    const id = boxOf(event);
    const label = id.slice("event ".length);
    const isRead = named.has(event) || prefixes.has(label);
    const box = add({ id, kind: "event", label, quiet: !isRead });
    if (label === event) continue;
    const member = box.members.find(({ name }) => name === event);
    if (member) member.first = Math.min(member.first, first);
    else box.members.push({ name: event, first });
  }

  for (const { change, to } of readers) {
    const id = to === undefined ? `projection ${change.name}` : `target ${to}`;
    for (const from of change.sources.flatMap(boxesOf)) {
      const arrow = connect(from, id, to === undefined ? "reads" : "delivers");
      if (to !== undefined && !arrow.names.includes(change.name)) arrow.names.push(change.name);
    }
  }

  /** The boxes a source reads. @param {string} source @returns {string[]} */
  function boxesOf(source) {
    if (source.startsWith("CRON(")) {
      const id = `schedule ${source}`;
      const [, schedule = source, zone = ""] = /^CRON\('(.*)', '(.*)'\)$/.exec(source) ?? [];
      return [add({ id, kind: "schedule", label: schedule, detail: zone }).id];
    }
    if (source === "log") return [add({ id: "event log", kind: "event", label: "every event" }).id];
    if (!source.includes(".")) return [`projection ${source}`];
    if (!isPrefix(source)) return [`event ${eventOf(source)}`];
    const inside = [...boxes.values()].filter(
      ({ id, kind, label }) =>
        kind === "event" && id !== `event ${source}` && covers(source, label),
    );
    const read = inside.filter(({ label }) => named.has(label) || prefixes.has(label));
    // Its own box is for the types that no other has.
    if (boxes.has(`event ${source}`) || read.length === 0) {
      return [
        add({ id: `event ${source}`, kind: "event", label: source }).id,
        ...read.map((b) => b.id),
      ];
    }
    return read.map(({ id }) => id);
  }

  const outside = writes.filter(({ writer }) => !target.has(writer));
  const crowd = shared(
    outside,
    ({ writer }) => writer,
    ({ event }) => boxOf(event),
  );
  /** @param {string} name */
  const writerBox = (name) =>
    target.has(name) ? `target ${name}` : `writer ${crowd.get(name) ?? name}`;
  for (const { writer, event, first } of writes) {
    const id = writerBox(writer);
    if (!target.has(writer)) {
      const label = id.slice("writer ".length);
      const box = add({ id, kind: "writer", label });
      const member = box.members.find(({ name }) => name === writer);
      if (label === writer) box.members = [];
      else if (member) member.first = Math.min(member.first, first);
      else box.members.push({ name: writer, first });
    }
    connect(id, boxOf(event), "writes", first);
  }
  return { boxes: [...boxes.values()], arrows: [...arrows.values()], boxOf, writerOf: writerBox };
}

/**
 * `github.push@1` is a version of `github.push`.
 * @param {string} source
 */
const eventOf = (source) => source.split("@")[0] ?? source;

/**
 * Names the box for things that would have the same arrows, if there are too many to draw each.
 * @param {Write[]} writes
 * @param {(write: Write) => string} nameOf
 * @param {(write: Write) => string} otherEndOf
 * @returns {Map<string, string>} By the thing's name.
 */
function shared(writes, nameOf, otherEndOf) {
  /** @type {Map<string, Set<string>>} */
  const ends = new Map();
  for (const write of writes) {
    const name = nameOf(write);
    ends.set(name, (ends.get(name) ?? new Set()).add(otherEndOf(write)));
  }
  /** @type {Map<string, string[]>} */
  const alike = new Map();
  for (const [name, others] of ends) {
    const key = [...others].sort().join("\n");
    alike.set(key, [...(alike.get(key) ?? []), name]);
  }
  const boxes = new Map();
  for (const names of alike.values()) {
    if (names.length <= ALIKE) continue;
    for (const name of names) boxes.set(name, `${names[0]} and others`);
  }
  return boxes;
}

/**
 * What an event touches: boxes, and arrows it's certain about. A subscription's arrow is only
 * certain once a delivery says so, because its `WHERE` could have left the event out.
 * @param {Picture} drawn
 * @param {LogEvent} event
 * @param {Row | undefined} data For an event that defines something.
 * @param {string[]} delivered The subscriptions that delivered it.
 * @returns {Set<string>}
 */
export function touched(drawn, event, data, delivered) {
  const [first, kind, verb] = event._event.split(".");
  const found = new Set([drawn.boxOf(event._event)]);
  if (first !== "system") {
    const writer = drawn.writerOf(event._appended_by);
    found.add(writer).add(`${writer} writes ${drawn.boxOf(event._event)}`);
  } else if (kind === "cron") {
    found.add(`schedule CRON('${data?.["schedule"]}', '${data?.["time_zone"]}')`);
  } else if (kind === "projection" || kind === "target") {
    found.add(`${kind} ${data?.["name"]}`);
  }
  // It's about these, whatever they read.
  const subject = kind === "subscription" ? data?.["name"] : data?.["subscription"];
  const isAbout = first === "system" && verb !== undefined && typeof subject === "string";
  for (const { id, from, to, names } of drawn.arrows) {
    const isRead = found.has(from) || from === "event log";
    if (isAbout && names.includes(subject)) found.add(id);
    else if (isRead && names.some((name) => delivered.includes(name))) found.add(id).add(to);
  }
  return found;
}
