import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import { useI18n, useLiveSettings } from "../../app/stores/settingsStore";
import type { NoticePayload } from "./noticeText";
import { NOTICE_EVENT, noticeText } from "./noticeText";
import styles from "./Toast.module.css";

/** Non-activating notice window for quick-switch and filter fallbacks. */
export function Toast() {
  useLiveSettings();
  const t = useI18n();
  const [notice, setNotice] = useState<NoticePayload | null>(null);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    listen<NoticePayload>(NOTICE_EVENT, (event) => setNotice(event.payload))
      .then((stop) => {
        if (active) unlisten = stop;
        else stop();
      })
      .catch(() => undefined);
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  return (
    <main className={styles.toast} role="status" aria-live="polite">
      {notice && (
        <>
          <span className={styles.dot} aria-hidden="true" />
          <span className={styles.message}>{noticeText(notice, t)}</span>
        </>
      )}
    </main>
  );
}
