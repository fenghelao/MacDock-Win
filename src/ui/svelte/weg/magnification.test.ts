import assert from "node:assert/strict";
import { test } from "node:test";
import { getDockIconGrowth, stepMagnificationValue } from "./magnification.ts";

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

test("stepMagnificationValue converges smoothly, stays frame-rate consistent, and snaps to zero", () => {
  const oneStep = stepMagnificationValue(0, 0.5, 33.3334, 0.38);
  const twoHalf = stepMagnificationValue(stepMagnificationValue(0, 0.5, 16.6667, 0.38), 0.5, 16.6667, 0.38);
  assert.ok(oneStep > 0 && oneStep < 0.5);
  assert.ok(Math.abs(oneStep - twoHalf) < 1e-6);
  assert.equal(stepMagnificationValue(0.0025, 0, 16.6667, 0.38, 0.002), 0);
  assert.equal(stepMagnificationValue(0.499, 0.5, 16.6667, 0.38, 0.002), 0.5);
});
