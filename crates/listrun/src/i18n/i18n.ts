import type { MessageKey } from "./messages";
import { enUS, zhCN } from "./messages";

export type Language = "zh-CN" | "en-US";

export const DEFAULT_LANGUAGE: Language = "zh-CN";

export const LANGUAGES: { value: Language; label: string }[] = [
  { value: "zh-CN", label: "中文" },
  { value: "en-US", label: "English" },
];

const catalogs: Record<Language, Record<MessageKey, string>> = {
  "zh-CN": zhCN,
  "en-US": enUS,
};

export function normalizeLanguage(language: string | undefined | null): Language {
  return language === "en-US" ? "en-US" : DEFAULT_LANGUAGE;
}

export function isMessageKey(key: string): key is MessageKey {
  return Object.prototype.hasOwnProperty.call(zhCN, key);
}

export type Translate = (key: MessageKey, vars?: Record<string, string | number>) => string;

/** Looks `key` up in `language` (Chinese when unknown) and fills `{name}` placeholders. */
export function translate(
  language: string | undefined | null,
  key: MessageKey,
  vars?: Record<string, string | number>,
): string {
  const template = catalogs[normalizeLanguage(language)][key];
  if (!vars) return template;
  return template.replace(
    /\{(\w+)\}/g,
    (whole, name: string) => Object.prototype.hasOwnProperty.call(vars, name) ? String(vars[name]) : whole,
  );
}

export function translator(language: string | undefined | null): Translate {
  return (key, vars) => translate(language, key, vars);
}
