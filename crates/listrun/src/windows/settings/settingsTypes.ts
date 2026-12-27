export interface IntegrationSettings {
  enabled: boolean;
  quick_switch: boolean;
  reverse_switch: boolean;
  recent_folders: boolean;
  quick_switch_hotkey: string;
  reverse_switch_hotkey: string;
  explorer_filter: boolean;
  explorer_filter_hotkey: string;
  filter_enter_action: "select" | "open";
  dialog_filter: boolean;
  /** Empty: the dialog popup shares `explorer_filter_hotkey`. */
  dialog_filter_hotkey: string;
  /** M4.3 type-to-filter (installs the only keyboard hook; on by default). */
  type_to_filter: boolean;
  /** M4.4 double Ctrl opens the quick switch (shares the hook; on by default). */
  double_ctrl: boolean;
  /** Maximum interval between the two Ctrl presses, 100–600 ms. */
  double_ctrl_interval_ms: number;
  double_ctrl_scope: "global" | "file_windows";
}

export interface AppConfig {
  version: number;
  hotkey: string;
  log_level: string;
  index_directories: string[];
  excluded_patterns: string[];
  theme: "system" | "light" | "dark";
  dpi_percent: number;
  launch_at_startup: boolean;
  language: "zh-CN" | "en-US";
  integration: IntegrationSettings;
}

export interface IndexLocation {
  id: number;
  path: string;
  enabled: boolean;
  exclude_patterns: string[];
  status: string;
  indexed_count: number;
  last_error: string | null;
}

export interface IntegrationStatus {
  enabled: boolean;
  explorer_filter?: boolean;
  dialog_filter?: boolean;
  context: { running: boolean; tracked_explorers: number };
  compat: { user_file: string; user_rules: number; default_rules: number; last_error: string | null };
  hotkeys: string[];
  hotkey_errors: string[];
  keyboard_hooks: number;
  /** The one keyboard hook shared by M4.3 and M4.4. */
  keyboard_hook?: {
    installed: boolean;
    type_to_filter: boolean;
    double_ctrl: boolean;
    triggers: number;
    double_ctrl_hits: number;
    slow_callbacks: number;
    max_callback_us: number;
  };
}

export const defaultIntegrationSettings: IntegrationSettings = {
  enabled: true,
  quick_switch: true,
  reverse_switch: true,
  recent_folders: true,
  quick_switch_hotkey: "Ctrl+Alt+G",
  reverse_switch_hotkey: "Ctrl+Alt+Shift+G",
  explorer_filter: true,
  explorer_filter_hotkey: "Ctrl+Alt+F",
  filter_enter_action: "select",
  dialog_filter: true,
  dialog_filter_hotkey: "",
  type_to_filter: true,
  double_ctrl: true,
  double_ctrl_interval_ms: 300,
  double_ctrl_scope: "global",
};

export const defaultAppConfig: AppConfig = {
  version: 2,
  hotkey: "Alt+Space",
  log_level: "info",
  index_directories: [],
  excluded_patterns: [
    "node_modules",
    ".git",
    "$RECYCLE.BIN",
    "System Volume Information",
    "target/debug",
    "target/release",
    "target/preview",
    ".venv",
    "venv",
    "CMakeFiles",
  ],
  theme: "system",
  dpi_percent: 100,
  launch_at_startup: false,
  language: "zh-CN",
  integration: defaultIntegrationSettings,
};

/** Fills fields missing from settings written by older versions. */
export function withDefaults(config: Partial<AppConfig>): AppConfig {
  return {
    ...defaultAppConfig,
    ...config,
    integration: { ...defaultIntegrationSettings, ...(config.integration ?? {}) },
  };
}
