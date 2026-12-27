import assert from "node:assert/strict";
import { test } from "node:test";
import { BadgeGlyph, WindowAttention } from "@seelen-ui/lib/types";
import { selectDockBadge } from "./badge.ts";

const window = {
  umid: "Example.Messenger",
  attention: WindowAttention.None,
  badgeValue: null,
  badgeIconPath: null,
  badgeUpdatedAt: 0,
  lastForegroundAt: 100,
};

test("uses the published unread count instead of summing copies across windows", () => {
  const counted = { ...window, badgeValue: 105 };
  const flashing = { ...window, attention: WindowAttention.Flashing };
  assert.deepEqual(selectDockBadge(null, [flashing, counted, counted], []), { type: "count", count: 105 });
});

test("keeps the newest native overlay, including app-rendered counts", () => {
  const older = { ...window, badgeIconPath: "old.png", badgeUpdatedAt: 200 };
  const newer = { ...window, badgeIconPath: "new.png", badgeUpdatedAt: 300, badgeValue: BadgeGlyph.NewMessage };
  assert.deepEqual(selectDockBadge(null, [older, newer], []), {
    type: "image",
    path: "new.png",
    updatedAt: 300,
  });
});

test("shows a dot for attention and clears it when the app clears its attention state", () => {
  for (const attention of [WindowAttention.Flashing, WindowAttention.Highlighted]) {
    assert.deepEqual(selectDockBadge(null, [{ ...window, attention }], []), { type: "dot" });
  }
  assert.deepEqual(selectDockBadge(null, [{ ...window, badgeValue: BadgeGlyph.NewMessage }], []), { type: "dot" });
  assert.equal(selectDockBadge(null, [window], []), null);
});

test("uses only matching toasts newer than the last foreground time as a generic dot", () => {
  const toast = { appUmid: window.umid, date: 200 };
  assert.deepEqual(selectDockBadge(null, [window], [toast, toast]), { type: "dot" });
  assert.deepEqual(selectDockBadge(window.umid, [], [toast]), { type: "dot" });
  assert.equal(selectDockBadge(null, [{ ...window, lastForegroundAt: 200 }], [toast]), null);
  assert.equal(selectDockBadge(null, [], [{ appUmid: "", date: 200 }, toast]), null);
});

test("shows a dot for tray-only attention while still preferring numeric counts", () => {
  assert.deepEqual(selectDockBadge(null, [], [], true), { type: "dot" });
  assert.deepEqual(selectDockBadge(null, [{ ...window, badgeValue: 7 }], [], true), { type: "count", count: 7 });
});
