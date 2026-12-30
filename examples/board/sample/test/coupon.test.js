import assert from "node:assert/strict";
import { test } from "node:test";

import { isValid } from "../src/coupon.js";

const june = { from: "2030-06-01", until: "2030-06-30" };

test("a coupon doesn't work before or after its time", () => {
  assert.equal(isValid(june, "2030-05-31"), false);
  assert.equal(isValid(june, "2030-07-01"), false);
});

test("a coupon still works on its last day", () => {
  assert.equal(isValid(june, "2030-06-30"), true);
});
