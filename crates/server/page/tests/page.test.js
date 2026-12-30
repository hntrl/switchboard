import assert from "node:assert/strict";
import { test } from "node:test";

import { Switchboard } from "@switchboard/sdk";
import { start, until } from "@switchboard/sdk/testing";

import { open, skip } from "./browser.js";
import { DEFINED, build } from "./ensemble.js";

/** @param {Awaited<ReturnType<typeof open>>} page @param {string} selector @returns {Promise<string[]>} */
const texts = (page, selector) =>
  page.run(`[...document.querySelectorAll(${JSON.stringify(selector)})].map((e) => e.textContent)`);

/** Presses the first match that says `label`. @param {Awaited<ReturnType<typeof open>>} page @param {string} selector @param {string} label */
const press = (page, selector, label) =>
  page.run(`[...document.querySelectorAll(${JSON.stringify(selector)})]
    .find((e) => e.textContent.includes(${JSON.stringify(label)}))
    .dispatchEvent(new Event("click"))`);

/** @param {Awaited<ReturnType<typeof open>>} page @param {number} position */
const slide = async (page, position) => {
  await page.run(`(() => {
    const slider = document.querySelector("#position");
    slider.value = ${position};
    slider.dispatchEvent(new Event("input"));
  })()`);
  const isThere = async () => {
    const [line] = await texts(page, "#event:not(:disabled)");
    return line?.startsWith(`#${position} `);
  };
  await until(isThere);
};

const lit = "[...document.querySelectorAll('.touched')].map((e) => e.dataset.id).sort()";

test("the page draws an ensemble, replays it and tells a key's story", { skip }, async (t) => {
  const url = await start(t, "map");
  const { check, deliver } = await build(url);
  const page = await open(t, `${url}/map`);
  await until(async () => (await texts(page, ".arrow.stuck")).length > 0);
  assert.deepEqual((await texts(page, ".arrow text")).sort(), ["fix_checks", "review_fixes"]);
  assert.deepEqual(await texts(page, ".box.target .note"), ["1 waiting"]);

  // Before anything happened there's the wiring, and nobody has written yet.
  await slide(page, DEFINED);
  assert.deepEqual(await texts(page, ".arrow.writes"), []);
  assert.equal((await texts(page, ".arrow.delivers")).length, 2);
  assert.deepEqual(await texts(page, ".arrow.stuck, .note"), [], "the present isn't the past");

  await slide(page, DEFINED + 2);
  assert.deepEqual(await page.run(lit), [
    "event agent.ci_fixer.fix_pushed",
    "event agent.ci_fixer.fix_pushed delivers target reviewer",
    "target ci_fixer",
    "target ci_fixer writes event agent.ci_fixer.fix_pushed",
    "target reviewer",
  ]);

  await press(page, "#map .arrow.delivers", "fix_checks");
  await until(async () => (await texts(page, ".choices li")).length === 2);
  await press(page, ".choices button", "101");
  await until(async () => (await texts(page, ".moments li")).length > 0);
  assert.deepEqual(await texts(page, ".moments .title"), [
    "ci.check.failed",
    "Delivered",
    "Run started",
    "agent.ci_fixer.fix_pushed",
    "Run ended",
    "agent.reviewer.fix_reviewed",
  ]);
  assert.equal(await page.run("document.querySelectorAll('.link').length"), 2);

  // A link opens a key.
  await page.run(`void (location.hash = 'at=${DEFINED + 2}&subscription=fix_checks&key=102')`);
  await until(async () => (await texts(page, ".moments .error")).length === 3);
  assert.match((await texts(page, ".moments .error"))[0] ?? "", /the checkout is dirty/);

  // A replay stays where it is when the log grows, and the head follows it.
  await check("failed", 103);
  const max = "Number(document.querySelector('#position').max)";
  await until(async () => (await page.run(max)) === DEFINED + 7);
  assert.match((await texts(page, "#event"))[0] ?? "", new RegExp(`^#${DEFINED + 2} `));
  await press(page, "#live", "Live");
  await until(async () => (await texts(page, "#event"))[0]?.startsWith(`#${DEFINED + 7} `));
  await deliver(
    "fix_checks",
    "INSERT INTO agent.ci_fixer.fix_pushed (repo, number, sha) VALUES ('acme/app', 103, 'c0ffee2')",
  );
  await until(async () => (await texts(page, "#event"))[0]?.startsWith(`#${DEFINED + 8} `));
});

test("an id that two writers used links nothing", { skip }, async (t) => {
  const url = await start(t, "map_ids");
  await build(url);
  const insert = `INSERT INTO ci.check.passed (_id, repo, number, name) VALUES ('same', 'a', 1, 'b')`;
  for (const worker of ["one", "two"]) await new Switchboard(url, { worker }).runStatement(insert);
  await new Switchboard(url, { worker: "three" }).runStatement(
    `INSERT INTO ci.check.failed IN RESPONSE TO ('same') (repo, number, name)
     VALUES ('a', 104, 'b')`,
  );
  const worker = new Switchboard(url);
  const [lease] = await worker.take("fix_checks", { lease: 60 });
  assert.ok(lease);
  const page = await open(t, `${url}/map#subscription=fix_checks&key=104`);
  await until(async () => (await texts(page, ".moments li")).length === 4);
  assert.equal(await page.run("document.querySelectorAll('.link').length"), 0);
});

test("what's in the log is shown as text", { skip }, async (t) => {
  const url = await start(t, "map_text");
  await build(url);
  const attack = `<img src=x onerror="document.title='run'">`;
  await new Switchboard(url, { worker: "mallory" }).runStatement(
    `INSERT INTO ci.check.failed (repo, number, name) VALUES ('${attack.replaceAll("'", "''")}', 1, 'b')`,
  );
  const page = await open(t, `${url}/map`);
  await until(async () => (await texts(page, "#event:not(:disabled)")).length > 0);
  await press(page, "#event", "ci.check.failed");
  await until(async () => (await texts(page, "pre")).some((text) => text.includes("onerror")));
  assert.equal(await page.run("document.querySelectorAll('img').length"), 0);
  assert.equal(await page.run("document.title"), "Switchboard map");
});
