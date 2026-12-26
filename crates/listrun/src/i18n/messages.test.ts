import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { isMessageKey, normalizeLanguage, translate, translator } from "./i18n.ts";
import { enUS, zhCN } from "./messages.ts";

const placeholders = (text: string) => [...text.matchAll(/\{(\w+)\}/g)].map((match) => match[1]).sort();

describe("messages", () => {
  it("has every key in both languages with non-empty text and the same placeholders", () => {
    const chinese = Object.keys(zhCN).sort();
    assert.deepEqual(Object.keys(enUS).sort(), chinese);
    for (const key of chinese) {
      const zh = zhCN[key as keyof typeof zhCN];
      const en = enUS[key as keyof typeof enUS];
      assert.notEqual(zh.trim(), "", key);
      assert.notEqual(en.trim(), "", key);
      assert.deepEqual(placeholders(en), placeholders(zh), key);
    }
  });

  it("defaults to Chinese and fills placeholders", () => {
    assert.equal(normalizeLanguage(undefined), "zh-CN");
    assert.equal(normalizeLanguage("fr-FR"), "zh-CN");
    assert.equal(translate(undefined, "settings.title"), "设置");
    assert.equal(translate("en-US", "settings.title"), "Settings");
    assert.equal(translate("zh-CN", "search.indexStatus", { state: "监视中", count: 3 }), "索引：监视中（3）");
    assert.equal(translator("en-US")("popup.more", { count: 5 }), "5 more not shown");
    // Unknown placeholders stay visible instead of silently vanishing.
    assert.equal(translate("en-US", "popup.more"), "{count} more not shown");
    assert.equal(isMessageKey("notice.elevated"), true);
    assert.equal(isMessageKey("notice.nope"), false);
  });
});
