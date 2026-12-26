import { invoke } from "@tauri-apps/api/core";
import { useEffect } from "react";
import { useSettingsStore } from "../../app/stores/settingsStore";

export function useSearchWindowSize(rows: number, enabled = true, settings = false) {
  const uiScale = useSettingsStore((state) => state.config.dpi_percent);
  const visibleRows = Math.min(rows, 12);
  useEffect(() => {
    if (!enabled) return;
    const timer = window.setTimeout(() => {
      void invoke("resize_search_window", { rows: visibleRows, settings }).catch(() => undefined);
    }, 80);
    return () => window.clearTimeout(timer);
  }, [visibleRows, enabled, settings, uiScale]);
}
