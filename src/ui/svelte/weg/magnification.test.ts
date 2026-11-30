import assert from "node:assert/strict";
import { test } from "node:test";
import { getDockIconGrowth } from "./magnification.ts";

test("the icon under the pointer grows the most and both neighbors grow equally", () => {
  const maxGrowth = 0.35;
  assert.equal(getDockIconGrowth(0, 96, maxGrowth), maxGrowth);
  assert.equal(getDockIconGrowth(-48, 96, maxGrowth), maxGrowth / 2);
  assert.equal(getDockIconGrowth(48, 96, maxGrowth), maxGrowth / 2);
  assert.ok(getDockIconGrowth(24.5, 96, maxGrowth) > getDockIconGrowth(48, 96, maxGrowth));
});

test("icons at or beyond the magnification radius stay at resting size", () => {
  assert.equal(getDockIconGrowth(96, 96, 0.35), 0);
  assert.equal(getDockIconGrowth(-120, 96, 0.35), 0);
});

test("the curve follows the configured icon size and spacing", () => {
  assert.equal(getDockIconGrowth(24, 48, 0.35), getDockIconGrowth(48, 96, 0.35));
  assert.equal(getDockIconGrowth(0, 0, 0.35), 0);
});
