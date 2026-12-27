import { SeelenWegSide } from "@seelen-ui/lib/types";
import assert from "node:assert/strict";
import { test } from "node:test";
import { computePreviewPlacement } from "./previewPlacement.ts";

test("Bottom Dock clears magnified icon and taskbar edge with gap", () => {
  const result = computePreviewPlacement({
    origin: { x: 0, y: 1000 },
    dpr: 1,
    dockSide: SeelenWegSide.Bottom,
    itemRect: { left: 200, top: 44, right: 246, bottom: 90 },
    iconRect: { left: 188, top: 10, right: 258, bottom: 84 },
    taskbarRect: { left: 0, top: 36, right: 800, bottom: 98 },
    gapCssPx: 6,
  });

  assert.deepEqual(result.desiredPosition, { x: 223, y: 1004 });
  assert.deepEqual(result.anchorRect, { left: 188, top: 1010, right: 258, bottom: 1090 });
});

test("Top, Left, and Right Dock orientations clear outward magnified edges", () => {
  const top = computePreviewPlacement({
    origin: { x: 0, y: 0 },
    dpr: 1,
    dockSide: SeelenWegSide.Top,
    itemRect: { left: 100, top: 8, right: 146, bottom: 54 },
    iconRect: { left: 90, top: 12, right: 156, bottom: 86 },
    taskbarRect: { left: 0, top: 0, right: 500, bottom: 62 },
    gapCssPx: 6,
  });
  assert.deepEqual(top.desiredPosition, { x: 123, y: 92 });
  assert.equal(top.anchorRect.bottom, 86);

  const left = computePreviewPlacement({
    origin: { x: 0, y: 200 },
    dpr: 1,
    dockSide: SeelenWegSide.Left,
    itemRect: { left: 8, top: 50, right: 54, bottom: 96 },
    iconRect: { left: 12, top: 40, right: 86, bottom: 106 },
    taskbarRect: { left: 0, top: 0, right: 62, bottom: 400 },
    gapCssPx: 6,
  });
  assert.deepEqual(left.desiredPosition, { x: 92, y: 273 });
  assert.equal(left.anchorRect.right, 86);

  const right = computePreviewPlacement({
    origin: { x: 1800, y: 200 },
    dpr: 1,
    dockSide: SeelenWegSide.Right,
    itemRect: { left: 66, top: 50, right: 112, bottom: 96 },
    iconRect: { left: 30, top: 40, right: 106, bottom: 106 },
    taskbarRect: { left: 58, top: 0, right: 120, bottom: 400 },
    gapCssPx: 6,
  });
  assert.deepEqual(right.desiredPosition, { x: 1824, y: 273 });
  assert.equal(right.anchorRect.left, 1830);
});

test("Dual-monitor negative coordinates and fractional DPI compute exact physical pixels", () => {
  const result = computePreviewPlacement({
    origin: { x: -1920, y: 920 },
    dpr: 1.25,
    dockSide: SeelenWegSide.Bottom,
    itemRect: { left: 400, top: 40, right: 448, bottom: 88 },
    iconRect: { left: 388, top: 12, right: 460, bottom: 84 },
    taskbarRect: { left: 0, top: 32, right: 1200, bottom: 96 },
    gapCssPx: 6,
  });

  assert.deepEqual(result.desiredPosition, {
    x: -1920 + Math.round(424 * 1.25),
    y: 920 + Math.round(6 * 1.25),
  });
  assert.deepEqual(result.anchorRect, {
    left: -1920 + Math.round(388 * 1.25),
    top: 920 + Math.round(12 * 1.25),
    right: -1920 + Math.round(460 * 1.25),
    bottom: 920 + Math.round(88 * 1.25),
  });
});

test("Falls back to taskbar edge when icon is not magnified beyond taskbar", () => {
  const result = computePreviewPlacement({
    origin: { x: 100, y: 900 },
    dpr: 1.5,
    dockSide: SeelenWegSide.Bottom,
    itemRect: { left: 200, top: 48, right: 248, bottom: 96 },
    taskbarRect: { left: 0, top: 40, right: 800, bottom: 104 },
    gapCssPx: 6,
  });

  assert.equal(result.anchorRect.top, 900 + 60);
  assert.equal(result.desiredPosition.y, 900 + 51);
});
