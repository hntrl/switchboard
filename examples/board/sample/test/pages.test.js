import assert from "node:assert/strict";
import { test } from "node:test";

import { pages } from "../src/pages.js";

test("full pages", () => {
  assert.equal(pages(20, 10), 2);
});

test("the last page can be half empty", () => {
  assert.equal(pages(21, 10), 3);
});
