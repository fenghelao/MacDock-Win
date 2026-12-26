import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { filterFolders, type RecentFolder } from "./recentFolderModel.ts";

const folder = (path: string): RecentFolder => ({ path, open_count: 1, last_opened_at: "2026-09-29 10:00:00" });

describe("filterFolders", () => {
  it("matches path fragments case-insensitively and keeps ranking order", () => {
    const folders = [folder("C:\\Work\\Reports"), folder("D:\\Photos"), folder("C:\\work-archive")];
    assert.deepEqual(filterFolders(folders, ""), folders);
    assert.deepEqual(filterFolders(folders, "  WORK ").map((item) => item.path), [
      "C:\\Work\\Reports",
      "C:\\work-archive",
    ]);
    assert.deepEqual(filterFolders(folders, "zzz"), []);
  });
});
