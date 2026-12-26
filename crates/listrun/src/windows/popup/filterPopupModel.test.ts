import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  activateMode,
  appendSeed,
  type Filtered,
  flattenRows,
  highlightSegments,
  keyHints,
  moveSelection,
  type SessionInfo,
  showsFolderSection,
} from "./filterPopupModel.ts";

const base: SessionInfo = {
  session: 1,
  target: "explorer",
  loading: false,
  folder_name: "Work",
  folder_path: "C:\\Work",
  item_count: 3,
  notices: [],
  can_select: true,
  enter_action: "select",
};

describe("filterPopupModel", () => {
  it("offers the keys that apply to the target", () => {
    assert.deepEqual(keyHints(base), ["popup.hint.select", "popup.hint.altOpen", "popup.hint.selectAll"]);
    assert.deepEqual(keyHints({ ...base, enter_action: "open" }), [
      "popup.hint.open",
      "popup.hint.altSelect",
      "popup.hint.selectAll",
    ]);
    assert.deepEqual(keyHints({ ...base, can_select: false }), ["popup.hint.open"]);
    assert.deepEqual(keyHints({ ...base, target: "dialog" }), ["popup.hint.write", "popup.hint.writeOnly"]);
    assert.deepEqual(keyHints({ ...base, target: "dialog", can_select: false }), ["popup.hint.copy"]);
    assert.deepEqual(keyHints(null), ["popup.hint.open"]);
  });

  it("shows the folder section while loading or when there is something to act on", () => {
    assert.equal(showsFolderSection(null), false);
    assert.equal(showsFolderSection({ ...base, can_select: false, loading: true }), true);
    assert.equal(showsFolderSection({ ...base, can_select: false }), false);
    // A dialog without a readable list still takes whole-disk rows...
    assert.equal(showsFolderSection({ ...base, target: "dialog", item_count: 0 }), false);
    // ...and one that cannot be written still lists its folder.
    assert.equal(showsFolderSection({ ...base, target: "dialog", can_select: false }), true);
  });

  it("highlights code-point positions, including CJK and astral characters", () => {
    assert.deepEqual(highlightSegments("Report", [0, 1, 2]), [
      { text: "Rep", hit: true },
      { text: "ort", hit: false },
    ]);
    // Rust counts chars (code points); "📁" is two UTF-16 units but one char.
    assert.deepEqual(highlightSegments("📁中文笔记", [1, 2]), [
      { text: "📁", hit: false },
      { text: "中文", hit: true },
      { text: "笔记", hit: false },
    ]);
    assert.deepEqual(highlightSegments("", [0]), []);
  });

  it("maps modifier keys to activation modes", () => {
    const keys = (shiftKey: boolean, ctrlKey: boolean, metaKey = false) => ({ shiftKey, ctrlKey, metaKey });
    assert.equal(activateMode(keys(false, false)), "primary");
    assert.equal(activateMode(keys(false, true)), "alternate");
    assert.equal(activateMode(keys(false, false, true)), "alternate");
    assert.equal(activateMode(keys(true, true)), "select_all");
  });

  it("moves the selection without wrapping and orders folder rows first", () => {
    assert.equal(moveSelection(0, -1, 3), 0);
    assert.equal(moveSelection(2, 1, 3), 2);
    assert.equal(moveSelection(1, 1, 3), 2);
    assert.equal(moveSelection(4, 1, 0), 0);
    const row = (key: string, section: "folder" | "global") => ({
      key,
      section,
      name: key,
      detail: "",
      is_folder: false,
      positions: [],
    });
    const result: Filtered = {
      generation: 1,
      folder: [row("f0", "folder")],
      folder_total: 1,
      global: [row("g1", "global")],
    };
    assert.deepEqual(flattenRows(result).map((item) => item.key), ["f0", "g1"]);
    assert.deepEqual(flattenRows(null), []);
  });

  it("applies typed seed text, backspace included", () => {
    assert.equal(appendSeed("", "r"), "r");
    assert.equal(appendSeed("re", "p"), "rep");
    assert.equal(appendSeed("rep", "\u0008"), "re");
    assert.equal(appendSeed("", "\u0008"), "");
    // Code points, not UTF-16 units: an emoji is removed whole.
    assert.equal(appendSeed("a😀", "\u0008b"), "ab");
  });
});
