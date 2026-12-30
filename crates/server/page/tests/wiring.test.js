import assert from "node:assert/strict";
import { test } from "node:test";

import { layout } from "../src/layout.js";
import { changed, picture, stops, wiringAt } from "../src/wiring.js";

/** @import { Change } from "../src/wiring.js" */

/** @param {number} position @param {string} name @returns {Change} */
const target = (position, name) => ({
  position,
  name,
  kind: "target",
  verb: "created",
  sources: [],
  data: { name, type: "codex" },
});

/** @param {number} position @param {string} name @param {string} to @param {string[]} sources @returns {Change} */
const subscription = (position, name, to, ...sources) => ({
  position,
  name,
  kind: "subscription",
  verb: "created",
  sources,
  data: { name, deliver_to: to },
});

/** @param {ReturnType<typeof picture>} drawn */
const arrows = ({ arrows }) => arrows.map(({ id }) => id).sort();

test("a wiring is what was there at a position", () => {
  const changes = [
    target(1, "a"),
    subscription(2, "s", "a", "x.y"),
    subscription(5, "s", "a", "x.z"),
    { ...subscription(8, "s", "a"), verb: "dropped" },
  ];
  const sources = (/** @type {number} */ position) =>
    wiringAt(changes, position).subscription.get("s")?.sources;
  assert.deepEqual([1, 2, 4, 5, 7, 8].map(sources), [
    undefined,
    ["x.y"],
    ["x.y"],
    ["x.z"],
    ["x.z"],
    undefined,
  ]);
});

test("a prefix is one box, and types that are read by name keep their own", () => {
  const wiring = wiringAt(
    [
      target(1, "a"),
      subscription(2, "all", "a", "gh.*"),
      subscription(3, "pushes", "a", "gh.push@1"),
      subscription(4, "daily", "a", "CRON('0 9 * * *', 'UTC')"),
    ],
    4,
  );
  const drawn = picture(wiring, [
    { writer: "gh", event: "gh.push", first: 5 },
    { writer: "gh", event: "gh.opened", first: 6 },
    { writer: "gh", event: "gh.closed", first: 7 },
    { writer: "a", event: "note.taken", first: 8 },
  ]);
  assert.deepEqual(arrows(drawn), [
    "event gh.* delivers target a",
    "event gh.push delivers target a",
    "schedule CRON('0 9 * * *', 'UTC') delivers target a",
    "target a writes event note.taken",
    "writer gh writes event gh.*",
    "writer gh writes event gh.push",
  ]);
  const group = drawn.boxes.find(({ label }) => label === "gh.*");
  assert.deepEqual(
    group?.members.map(({ name }) => name),
    ["gh.opened", "gh.closed"],
  );
});

test("what would have the same arrows is one box, if there's a lot of it", () => {
  const wiring = wiringAt([target(1, "a"), subscription(2, "s", "a", "x.y")], 2);
  const writers = ["w1", "w2", "w3", "w4"].map((writer) => ({ writer, event: "x.y", first: 3 }));
  const unread = ["1", "2", "3", "4"].map((n) => ({ writer: "a", event: `o.t${n}`, first: 4 }));
  const { boxes } = picture(wiring, [...writers, ...unread]);
  assert.deepEqual(
    boxes.map(({ kind, members }) => [kind, members.length]),
    [
      ["target", 0],
      ["event", 0],
      ["event", 4],
      ["writer", 4],
    ],
  );
});

test("the map changes with a definition, and the first time a type is written", () => {
  const changes = [target(1, "a"), subscription(2, "s", "a", "x.y"), target(4, "b")];
  const writes = [{ writer: "w", event: "x.y", first: 3 }];
  const all = stops(changes, writes);
  assert.deepEqual(
    all.map(({ position }) => position),
    [1, 2, 3, 4],
  );
  const drawn = picture(wiringAt(changes, 4), writes);
  assert.deepEqual(
    all.map((stop) => [...changed(drawn, stop)]),
    [
      ["target a"],
      ["event x.y delivers target a"],
      ["writer w", "event x.y", "writer w writes event x.y"],
      ["target b"],
    ],
  );
});

test("boxes don't overlap, and arrows go right except to close a circle", () => {
  const names = ["w", "e", "a", "f", "b"];
  const boxes = names.map((id) => ({ id, width: 100, height: 40 }));
  const links = ["we", "ea", "eb", "af", "fb", "be"].map((id) => ({
    id,
    from: id[0] ?? "",
    to: id[1] ?? "",
  }));
  const { places, routes, width, height } = layout(boxes, links);
  const all = [...places.values()];
  for (const [at, a] of all.entries()) {
    assert.ok(a.x >= 0 && a.y >= 0 && a.x + a.width <= width && a.y + a.height <= height);
    for (const b of all.slice(at + 1)) {
      const isApart =
        a.x + a.width < b.x || b.x + b.width < a.x || a.y + a.height < b.y || b.y + b.height < a.y;
      assert.ok(isApart);
    }
  }
  for (const [id, points] of routes) {
    const [first, last] = [points[0]?.x ?? 0, points.at(-1)?.x ?? 0];
    assert.equal(first < last, id !== "be", id);
  }
});

test("a box that writes what it reads is drawn", () => {
  const boxes = ["e", "a"].map((id) => ({ id, width: 100, height: 40 }));
  const links = [
    { id: "ea", from: "e", to: "a" },
    { id: "ae", from: "a", to: "e" },
  ];
  assert.equal(layout(boxes, links).routes.size, 2);
  assert.deepEqual(layout([], []).places.size, 0);
});
