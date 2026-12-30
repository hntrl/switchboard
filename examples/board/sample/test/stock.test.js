import assert from "node:assert/strict";
import { test } from "node:test";

import { lowest } from "../src/stock.js";

test("it gives as many as asked", () => {
  assert.equal(lowest([{ name: "cup", left: 3 }], 1).length, 1);
});

test("9 left comes before 10 left", () => {
  const products = [
    { name: "cup", left: 10 },
    { name: "teapot", left: 9 },
  ];
  assert.deepEqual(lowest(products, 2), ["9 teapot", "10 cup"]);
});
