import assert from "node:assert/strict";
import { test } from "node:test";

import { format } from "../src/price.js";

test("a price has dollars and cents", () => {
  assert.equal(format(1999), "$19.99");
});

test("a round price keeps its zeros", () => {
  assert.equal(format(500), "$5.00");
});
