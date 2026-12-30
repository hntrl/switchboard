import assert from "node:assert/strict";
import { test } from "node:test";

import { initials } from "../src/initials.js";

test("initials are the first letters of a name", () => {
  assert.equal(initials("ada lovelace"), "AL");
});

test("extra spaces in a name don't matter", () => {
  assert.equal(initials(" Grace  Hopper "), "GH");
});
