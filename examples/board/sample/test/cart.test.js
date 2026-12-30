import assert from "node:assert/strict";
import { test } from "node:test";

import { total } from "../src/cart.js";

test("a cart costs what's in it", () => {
  assert.equal(
    total([
      { price: 250, quantity: 2 },
      { price: 100, quantity: 1 },
    ]),
    600,
  );
});

test("an empty cart costs nothing", () => {
  assert.equal(total([]), 0);
});
