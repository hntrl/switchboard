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

/** @param {Awaited<ReturnType<typeof open>>} page */
const line = async (page) => (await texts(page, "#stop"))[0] ?? "";

const lit = "[...document.querySelectorAll('.changed')].map((e) => e.dataset.id).sort()";

test("the page draws what's defined, follows it and replays it", { skip }, async (t) => {
  const url = await start(t, "map");
  await build(url);
  const page = await open(t, `${url}/map`);
  await until(async () => (await texts(page, ".arrow")).length > 0);
  assert.deepEqual((await texts(page, ".arrow text")).sort(), ["fix_checks", "review_fixes"]);
  assert.deepEqual(
    await page.run("[...document.querySelectorAll('.arrow')].map((e) => e.dataset.id).sort()"),
    [
      "event agent.ci_fixer.fix_pushed delivers target reviewer",
      "event ci.check.* reads projection checks",
      "event ci.check.failed delivers target ci_fixer",
      "event ci.check.failed reads projection checks",
      "target ci_fixer writes event agent.ci_fixer.fix_pushed",
      "target reviewer writes event agent.reviewer.fix_reviewed",
      "writer ci writes event ci.check.*",
      "writer ci writes event ci.check.failed",
    ],
  );
  assert.match(await line(page), /^#15 agent\.reviewer\.fix_reviewed first written by reviewer$/);

  await press(page, "#back", "");
  await press(page, "#back", "");
  assert.match(await line(page), /^#13 agent\.ci_fixer\.fix_pushed first written by ci_fixer$/);
  assert.deepEqual(await page.run(lit), [
    "event agent.ci_fixer.fix_pushed",
    "target ci_fixer",
    "target ci_fixer writes event agent.ci_fixer.fix_pushed",
  ]);

  // A link opens a position. Everything was defined at that one, and nobody had written yet.
  await page.run(`void (location.hash = "at=${DEFINED}")`);
  await until(async () => (await line(page)).startsWith(`#${DEFINED} projection checks created`));
  assert.deepEqual(await texts(page, ".arrow.writes"), []);
  assert.equal((await texts(page, ".arrow.delivers")).length, 2);

  // A replay stays where it is when the map changes, and the head follows it.
  const ada = new Switchboard(url, { worker: "ada" });
  const max = "Number(document.querySelector('#position').max)";
  const before = await page.run(max);
  await ada.runStatement("DROP SUBSCRIPTION review_fixes");
  await until(async () => (await page.run(max)) === before + 1);
  assert.equal((await texts(page, ".arrow.delivers")).length, 2);
  await press(page, "#live", "Live");
  assert.match(await line(page), /^#16 subscription review_fixes dropped$/);
  assert.equal((await texts(page, ".arrow.delivers")).length, 1);
  await ada.runStatement("DROP PROJECTION checks");
  await until(async () => (await line(page)) === "#17 projection checks dropped");
  assert.deepEqual(await texts(page, ".arrow.reads"), []);
});

test("what's in the log is shown as text", { skip }, async (t) => {
  const url = await start(t, "map_text");
  await build(url);
  const attack = `<img src=x onerror="document.title='run'">`;
  await new Switchboard(url, { worker: "mallory" }).runStatement(
    `CREATE SUBSCRIPTION odd AS SELECT * FROM ci.check.failed
     WHERE name = '${attack.replaceAll("'", "''")}' PARTITION BY number
     DELIVER TO ci_fixer WITH (prompt = 'x')`,
  );
  const page = await open(t, `${url}/map`);
  await until(async () => (await texts(page, ".arrow.delivers")).length > 0);
  await press(page, ".arrow.delivers", "2 subscriptions");
  assert.deepEqual(await texts(page, "#details h2"), ["fix_checks", "odd"]);
  assert.match((await texts(page, "pre")).join(""), /onerror/);
  assert.equal(await page.run("document.querySelectorAll('img').length"), 0);
  assert.equal(await page.run("document.title"), "Switchboard map");
});
