import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect } from "react";
import { create } from "./createStore";
import { normalizeLanguage, type Translate, translator } from "../../i18n/i18n";
import { type AppConfig, defaultAppConfig, withDefaults } from "../../windows/settings/settingsTypes";

/** Settings broadcast by the backend after every save/restore. */
export const SETTINGS_EVENT = "settings:changed";

interface SettingsState {
  config: AppConfig;
  setConfig: (config: AppConfig) => void;
}

export const useSettingsStore = create<SettingsState>((set) => ({
  config: defaultAppConfig,
  setConfig: (config) => set({ config: withDefaults(config) }),
}));

function isConfig(value: unknown): value is AppConfig {
  return Boolean(value && typeof value === "object" && "theme" in value);
}

/** Applies theme and scale of `config` to the document. */
export function applyAppearance(config: AppConfig) {
  const root = document.documentElement;
  root.dataset.theme = config.theme;
  root.lang = normalizeLanguage(config.language);
  root.style.setProperty("--ui-scale", String(config.dpi_percent / 100));
}

/**
 * Window root hook: loads the settings once and follows the config
 * subscription channel, so language/theme changes apply without a restart.
 */
export function useLiveSettings(): AppConfig {
  const config = useSettingsStore((state) => state.config);
  const setConfig = useSettingsStore((state) => state.setConfig);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    void invoke<AppConfig>("get_settings")
      .then((loaded) => {
        if (active && isConfig(loaded)) setConfig(loaded);
      })
      .catch(() => undefined);
    listen<AppConfig>(SETTINGS_EVENT, (event) => {
      if (isConfig(event.payload)) setConfig(event.payload);
    })
      .then((stop) => {
        if (active) unlisten = stop;
        else stop();
      })
      .catch(() => undefined);
    return () => {
      active = false;
      unlisten?.();
    };
  }, [setConfig]);

  useEffect(() => applyAppearance(config), [config]);
  return config;
}

/** Translator for the saved UI language. */
export function useI18n(): Translate {
  const language = useSettingsStore((state) => state.config.language);
  return translator(language);
}
