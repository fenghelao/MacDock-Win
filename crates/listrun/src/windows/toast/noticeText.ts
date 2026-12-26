import type { Translate } from "../../i18n/i18n";
import { isMessageKey } from "../../i18n/i18n";

export const NOTICE_EVENT = "quick-switch:notice";

export interface NoticePayload {
  message: string;
  code?: string | null;
  copied?: boolean;
}

/** Text of a notice in the UI language; the backend message is the fallback. */
export function noticeText(notice: NoticePayload, t: Translate): string {
  const code = notice.code ?? "";
  const candidates = [`toast.${code}`, code.startsWith("filter_") ? `notice.${code.slice("filter_".length)}` : ""];
  const key = code ? candidates.find(isMessageKey) : undefined;
  if (!key) return notice.message;
  return notice.copied ? `${t(key)}${t("toast.copied")}` : t(key);
}
