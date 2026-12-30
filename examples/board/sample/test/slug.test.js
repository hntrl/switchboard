import assert from "node:assert/strict";
import { test } from "node:test";

import { slug } from "../src/slug.js";

test("a slug is in lowercase", () => {
  assert.equal(slug("Teapot"), "teapot");
});

test("every space in a slug is a dash", () => {
  assert.equal(slug("Large Blue Teapot"), "large-blue-teapot");
});
