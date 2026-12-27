import { invoke } from "@tauri-apps/api/core";
import type { ReactNode } from "react";
import { useEffect, useState } from "react";
import { LANGUAGES, translator } from "../../i18n/i18n";
import type { AppConfig, IndexLocation, IntegrationSettings, IntegrationStatus } from "./settingsTypes";
import { withDefaults } from "./settingsTypes";
import styles from "./SettingsPanel.module.css";

interface SettingsPanelProps {
  config: AppConfig;
  locations: IndexLocation[];
  onClose: () => void;
  onConfigSaved: (config: AppConfig) => void;
  onRefresh: () => void;
}

function errorDetail(error: unknown): string {
  if (
    error &&
    typeof error === "object" &&
    "message" in error &&
    typeof error.message === "string"
  ) {
    return `: ${error.message}`;
  }
  return "";
}

/** iOS grouped-list section with an optional footnote. */
function Group({
  title,
  footer,
  children,
}: {
  title: string;
  footer?: string;
  children: ReactNode;
}) {
  return (
    <section className={styles.group} aria-label={title}>
      <h2 className={styles.groupTitle}>{title}</h2>
      <div className={styles.card}>{children}</div>
      {footer && <p className={styles.groupFooter}>{footer}</p>}
    </section>
  );
}

/** One list cell: label (and hint) on the left, control on the right. */
function Cell({ label, hint, children }: { label: string; hint?: string; children: ReactNode }) {
  return (
    <div className={styles.cell}>
      <span className={styles.cellLabel}>
        {label}
        {hint && <small>{hint}</small>}
      </span>
      {children}
    </div>
  );
}

function Switch({
  label,
  checked,
  disabled,
  onChange,
}: {
  label: string;
  checked: boolean;
  disabled?: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <input
      className="ios-switch"
      type="checkbox"
      role="switch"
      aria-label={label}
      checked={checked}
      disabled={disabled}
      onChange={(event) => onChange(event.currentTarget.checked)}
    />
  );
}

function Segmented<T extends string>({
  label,
  value,
  options,
  disabled,
  onChange,
}: {
  label: string;
  value: T;
  options: { value: T; label: string }[];
  disabled?: boolean;
  onChange: (value: T) => void;
}) {
  return (
    <div className="ios-segmented" role="group" aria-label={label}>
      {options.map((option) => (
        <button
          key={option.value}
          type="button"
          aria-pressed={option.value === value}
          disabled={disabled}
          onClick={() => onChange(option.value)}
        >
          {option.label}
        </button>
      ))}
    </div>
  );
}

export function SettingsPanel({
  config,
  locations,
  onClose,
  onConfigSaved,
  onRefresh,
}: SettingsPanelProps) {
  const [draft, setDraft] = useState(() => withDefaults(config));
  const [restorePath, setRestorePath] = useState("");
  const [locationPath, setLocationPath] = useState("");
  const [addingLocation, setAddingLocation] = useState(false);
  const [locationError, setLocationError] = useState("");
  const [message, setMessage] = useState("");
  const [status, setStatus] = useState<IntegrationStatus | null>(null);
  const integration = draft.integration;
  // The page previews the chosen language at once; other windows switch
  // when the settings are saved (config subscription channel).
  const t = translator(draft.language);

  const refreshStatus = () => {
    void invoke<IntegrationStatus>("get_integration_status")
      .then((loaded) => {
        if (loaded && typeof loaded === "object" && "context" in loaded) setStatus(loaded);
      })
      .catch(() => undefined);
  };

  useEffect(refreshStatus, []);

  const setIntegration = (patch: Partial<IntegrationSettings>) => {
    setDraft({ ...draft, integration: { ...integration, ...patch } });
  };

  const save = () => {
    const next = {
      ...draft,
      index_directories: locations.map((location) => location.path),
      excluded_patterns: draft.excluded_patterns.filter(Boolean),
    };
    void invoke<AppConfig>("save_settings", { settings: next })
      .then((saved) => {
        onConfigSaved(saved);
        setMessage(t("settings.saved"));
        refreshStatus();
      })
      .catch((error: unknown) => setMessage(t("settings.saveFailed", { detail: errorDetail(error) })));
  };

  const addLocation = () => {
    const path = locationPath.trim();
    if (!path || addingLocation) return;
    setAddingLocation(true);
    setLocationError("");
    void invoke("add_index_location", {
      path,
      excludePatterns: draft.excluded_patterns.filter(Boolean),
    })
      .then(() => {
        setLocationPath("");
        onRefresh();
      })
      .catch(() => setLocationError(t("search.addFailed")))
      .finally(() => setAddingLocation(false));
  };

  const backup = () => {
    void invoke<string>("backup_data")
      .then((path) => setMessage(t("settings.backupCreated", { path })))
      .catch(() => setMessage(t("settings.backupFailed")));
  };

  const restore = () => {
    if (!restorePath.trim()) return;
    void invoke<AppConfig>("restore_data", { backupPath: restorePath.trim() })
      .then((restored) => {
        setDraft(withDefaults(restored));
        onConfigSaved(restored);
        onRefresh();
        setMessage(t("settings.restored"));
      })
      .catch(() => setMessage(t("settings.restoreFailed")));
  };

  const report = () => {
    void invoke<string>("write_crash_report", {
      kind: "manual",
      message: "User requested a diagnostic report",
      context: "settings",
    })
      .then((path) => setMessage(t("settings.reportCreated", { path })))
      .catch(() => setMessage(t("settings.reportFailed")));
  };

  const off = !integration.enabled;
  const dpiFill = `${((draft.dpi_percent - 75) / (200 - 75)) * 100}%`;
  const doubleCtrlOff = off || !integration.quick_switch || !integration.double_ctrl;
  const doubleCtrlFill = `${((integration.double_ctrl_interval_ms - 100) / (600 - 100)) * 100}%`;
  const hook = status?.keyboard_hook;

  return (
    <section className={styles.panel} data-theme={draft.theme} aria-label={t("settings.title")}>
      <header className={styles.navBar}>
        <button className="ios-button-plain" type="button" onClick={onClose}>
          ‹ {t("settings.back")}
        </button>
        <h1>{t("settings.title")}</h1>
        <button className={`ios-button-plain ${styles.saveButton}`} type="button" onClick={save}>
          {t("settings.save")}
        </button>
      </header>
      <div className={styles.content}>
        <Group title={t("settings.general")}>
          <Cell label={t("settings.hotkey")}>
            <input
              className={styles.textField}
              aria-label={t("settings.hotkey")}
              value={draft.hotkey}
              onChange={(event) => setDraft({ ...draft, hotkey: event.currentTarget.value })}
            />
          </Cell>
          <Cell label={t("settings.language")}>
            <Segmented
              label={t("settings.language")}
              value={draft.language}
              options={LANGUAGES}
              onChange={(language) => setDraft({ ...draft, language })}
            />
          </Cell>
          <Cell label={t("settings.startup")}>
            <Switch
              label={t("settings.startup")}
              checked={draft.launch_at_startup}
              onChange={(checked) => setDraft({ ...draft, launch_at_startup: checked })}
            />
          </Cell>
        </Group>

        <Group title={t("settings.appearance")} footer={t("settings.themeHint")}>
          <Cell label={t("settings.theme")}>
            <Segmented
              label={t("settings.theme")}
              value={draft.theme}
              options={[
                { value: "system", label: t("settings.theme.system") },
                { value: "light", label: t("settings.theme.light") },
                { value: "dark", label: t("settings.theme.dark") },
              ]}
              onChange={(theme) => setDraft({ ...draft, theme })}
            />
          </Cell>
          <Cell label={`${t("settings.dpi")} · ${draft.dpi_percent}%`}>
            <input
              className={`ios-slider ${styles.slider}`}
              style={{ "--fill": dpiFill } as React.CSSProperties}
              aria-label={t("settings.dpi")}
              type="range"
              min="75"
              max="200"
              step="5"
              value={draft.dpi_percent}
              onChange={(event) => setDraft({ ...draft, dpi_percent: Number(event.currentTarget.value) })}
            />
          </Cell>
        </Group>

        <Group title={t("settings.exclusions")} footer={t("settings.exclusionsHint")}>
          <textarea
            className={styles.textArea}
            aria-label={t("settings.exclusions")}
            rows={3}
            value={draft.excluded_patterns.join("\n")}
            onChange={(event) => setDraft({ ...draft, excluded_patterns: event.currentTarget.value.split(/\r?\n/) })}
          />
        </Group>

        <Group title={t("settings.integration")} footer={t("settings.integration.footer")}>
          <Cell label={t("settings.integration.enable")}>
            <Switch
              label={t("settings.integration.enable")}
              checked={integration.enabled}
              onChange={(enabled) => setIntegration({ enabled })}
            />
          </Cell>
          <Cell label={t("settings.quickSwitch")} hint={t("settings.quickSwitchHint")}>
            <Switch
              label={t("settings.quickSwitch")}
              disabled={off}
              checked={integration.quick_switch}
              onChange={(quick_switch) => setIntegration({ quick_switch })}
            />
          </Cell>
          <Cell label={t("settings.quickSwitchHotkey")}>
            <input
              className={styles.textField}
              aria-label={t("settings.quickSwitchHotkey")}
              disabled={off || !integration.quick_switch}
              value={integration.quick_switch_hotkey}
              onChange={(event) => setIntegration({ quick_switch_hotkey: event.currentTarget.value })}
            />
          </Cell>
          <Cell label={t("settings.reverseSwitch")} hint={t("settings.reverseSwitchHint")}>
            <Switch
              label={t("settings.reverseSwitch")}
              disabled={off}
              checked={integration.reverse_switch}
              onChange={(reverse_switch) => setIntegration({ reverse_switch })}
            />
          </Cell>
          <Cell label={t("settings.reverseSwitchHotkey")}>
            <input
              className={styles.textField}
              aria-label={t("settings.reverseSwitchHotkey")}
              disabled={off || !integration.reverse_switch}
              value={integration.reverse_switch_hotkey}
              onChange={(event) => setIntegration({ reverse_switch_hotkey: event.currentTarget.value })}
            />
          </Cell>
          <Cell label={t("settings.recentFolders")}>
            <Switch
              label={t("settings.recentFolders")}
              disabled={off}
              checked={integration.recent_folders}
              onChange={(recent_folders) => setIntegration({ recent_folders })}
            />
          </Cell>
        </Group>

        <Group title={t("settings.filter")} footer={t("settings.enterActionHint")}>
          <Cell label={t("settings.filter.enable")} hint={t("settings.filterHint")}>
            <Switch
              label={t("settings.filter.enable")}
              disabled={off}
              checked={integration.explorer_filter}
              onChange={(explorer_filter) => setIntegration({ explorer_filter })}
            />
          </Cell>
          <Cell label={t("settings.filterHotkey")}>
            <input
              className={styles.textField}
              aria-label={t("settings.filterHotkey")}
              // File dialogs share this chord unless they have their own.
              disabled={off || (!integration.explorer_filter && !integration.dialog_filter)}
              value={integration.explorer_filter_hotkey}
              onChange={(event) => setIntegration({ explorer_filter_hotkey: event.currentTarget.value })}
            />
          </Cell>
          <Cell label={t("settings.enterAction")}>
            <Segmented
              label={t("settings.enterAction")}
              value={integration.filter_enter_action}
              disabled={off || !integration.explorer_filter}
              options={[
                { value: "select", label: t("settings.enterAction.select") },
                { value: "open", label: t("settings.enterAction.open") },
              ]}
              onChange={(filter_enter_action) => setIntegration({ filter_enter_action })}
            />
          </Cell>
        </Group>

        <Group title={t("settings.dialogFilter")} footer={t("settings.dialogFilterFooter")}>
          <Cell label={t("settings.dialogFilter.enable")} hint={t("settings.dialogFilterHint")}>
            <Switch
              label={t("settings.dialogFilter.enable")}
              disabled={off}
              checked={integration.dialog_filter}
              onChange={(dialog_filter) => setIntegration({ dialog_filter })}
            />
          </Cell>
          <Cell label={t("settings.dialogFilterHotkey")}>
            <input
              className={styles.textField}
              aria-label={t("settings.dialogFilterHotkey")}
              disabled={off || !integration.dialog_filter}
              placeholder={`${t("settings.dialogFilterHotkeyPlaceholder")} (${integration.explorer_filter_hotkey})`}
              value={integration.dialog_filter_hotkey}
              onChange={(event) => setIntegration({ dialog_filter_hotkey: event.currentTarget.value })}
            />
          </Cell>
        </Group>

        <Group title={t("settings.typeToFilter")} footer={t("settings.typeToFilterFooter")}>
          <Cell label={t("settings.typeToFilter.enable")} hint={t("settings.typeToFilterHint")}>
            <Switch
              label={t("settings.typeToFilter.enable")}
              // Opens the Explorer or file-dialog popup, so one of them must be on.
              disabled={off || (!integration.explorer_filter && !integration.dialog_filter)}
              checked={integration.type_to_filter}
              onChange={(type_to_filter) => setIntegration({ type_to_filter })}
            />
          </Cell>
        </Group>

        <Group title={t("settings.doubleCtrl")} footer={t("settings.doubleCtrlFooter")}>
          <Cell label={t("settings.doubleCtrl.enable")} hint={t("settings.doubleCtrlHint")}>
            <Switch
              label={t("settings.doubleCtrl.enable")}
              // Opens the quick switch, so that must be on.
              disabled={off || !integration.quick_switch}
              checked={integration.double_ctrl}
              onChange={(double_ctrl) => setIntegration({ double_ctrl })}
            />
          </Cell>
          <Cell
            label={`${t("settings.doubleCtrlInterval")} · ${integration.double_ctrl_interval_ms} ms`}
          >
            <input
              className={`ios-slider ${styles.slider}`}
              style={{ "--fill": doubleCtrlFill } as React.CSSProperties}
              aria-label={t("settings.doubleCtrlInterval")}
              type="range"
              min="100"
              max="600"
              step="25"
              disabled={doubleCtrlOff}
              value={integration.double_ctrl_interval_ms}
              onChange={(event) => setIntegration({ double_ctrl_interval_ms: Number(event.currentTarget.value) })}
            />
          </Cell>
          <Cell label={t("settings.doubleCtrlScope")}>
            <Segmented
              label={t("settings.doubleCtrlScope")}
              value={integration.double_ctrl_scope}
              disabled={doubleCtrlOff}
              options={[
                { value: "global", label: t("settings.doubleCtrlScope.global") },
                { value: "file_windows", label: t("settings.doubleCtrlScope.fileWindows") },
              ]}
              onChange={(double_ctrl_scope) => setIntegration({ double_ctrl_scope })}
            />
          </Cell>
        </Group>

        {status && (
          <Group title={t("settings.diagnostics")}>
            <div className={styles.diagnostics} aria-label={t("settings.diagnosticsLabel")}>
              <span>
                {t("settings.contextService", {
                  state: status.context.running ? t("settings.running") : t("settings.stopped"),
                })}
              </span>
              <span>{t("settings.keyboardHooks", { count: status.keyboard_hooks })}</span>
              {hook?.type_to_filter && <span>{t("settings.typeToFilterStats", { triggers: hook.triggers })}</span>}
              {hook?.double_ctrl && <span>{t("settings.doubleCtrlStats", { hits: hook.double_ctrl_hits })}</span>}
              {hook?.installed && (
                <span>
                  {t("settings.hookTiming", {
                    slow: hook.slow_callbacks,
                    max: hook.max_callback_us,
                  })}
                </span>
              )}
              <span>
                {t("settings.compatRules", {
                  builtin: status.compat.default_rules,
                  user: status.compat.user_rules,
                })}
              </span>
              {status.compat.last_error && (
                <span role="alert">
                  {t("settings.compatError", { error: status.compat.last_error })}
                </span>
              )}
              {status.hotkey_errors.map((error) => (
                <span key={error} role="alert">
                  {t("settings.hotkeyUnavailable", { error })}
                </span>
              ))}
            </div>
          </Group>
        )}

        <Group title={t("settings.locations")} footer={t("settings.recommendedLocationsHint")}>
          <div className={styles.recovery}>
            <input
              className={styles.textField}
              aria-label={t("search.indexDirectory")}
              placeholder={t("search.indexDirectoryPlaceholder")}
              value={locationPath}
              onChange={(event) => setLocationPath(event.currentTarget.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && !event.isComposing) addLocation();
              }}
            />
            <button
              className="ios-button"
              type="button"
              disabled={addingLocation || !locationPath.trim()}
              onClick={addLocation}
            >
              {t("search.addDirectory")}
            </button>
            <button
              className="ios-button-plain"
              type="button"
              onClick={() => void invoke("apply_recommended_index_locations").then(onRefresh)}
            >
              {t("settings.recommendedLocations")}
            </button>
          </div>
          {locationError && (
            <p className={styles.placeholder} role="alert">
              {locationError}
            </p>
          )}
          {locations.length === 0 && <p className={styles.placeholder}>{t("settings.noLocations")}</p>}
          {locations.map((location) => (
            <div className={styles.location} key={location.id}>
              <div className={styles.locationTitle}>
                <span title={location.path}>{location.path}</span>
                <small>
                  {location.status} ({location.indexed_count})
                </small>
              </div>
              <textarea
                key={`${location.id}:${location.exclude_patterns.join("\n")}`}
                className={styles.textArea}
                rows={2}
                aria-label={t("settings.exclusionsFor", { path: location.path })}
                defaultValue={location.exclude_patterns.join("\n")}
                onBlur={(event) => {
                  const patterns = event.currentTarget.value
                    .split(/\r?\n/)
                    .map((value) => value.trim())
                    .filter(Boolean);
                  if (patterns.join("\n") !== location.exclude_patterns.join("\n")) {
                    void invoke("update_index_location_exclusions", {
                      id: location.id,
                      excludePatterns: patterns,
                    }).then(onRefresh);
                  }
                }}
              />
              <div className={styles.locationActions}>
                <button
                  className="ios-button-plain"
                  type="button"
                  onClick={() =>
                    void invoke("set_index_location_enabled", {
                      id: location.id,
                      enabled: !location.enabled,
                    }).then(onRefresh)}
                >
                  {location.enabled ? t("settings.pause") : t("settings.resume")}
                </button>
                <button
                  className={`ios-button-plain ${styles.destructive}`}
                  type="button"
                  onClick={() => void invoke("remove_index_location", { id: location.id }).then(onRefresh)}
                >
                  {t("settings.remove")}
                </button>
              </div>
              {location.last_error && <small role="alert">{location.last_error}</small>}
            </div>
          ))}
        </Group>

        <Group title={t("settings.recovery")}>
          <div className={styles.recovery}>
            <button className="ios-button" type="button" onClick={backup}>
              {t("settings.createBackup")}
            </button>
            <input
              className={styles.textField}
              aria-label={t("settings.backupDirectory")}
              placeholder={t("settings.backupDirectory")}
              value={restorePath}
              onChange={(event) => setRestorePath(event.currentTarget.value)}
            />
            <button className="ios-button" type="button" onClick={restore}>
              {t("settings.restore")}
            </button>
          </div>
          <div className={styles.recovery}>
            <button className="ios-button" type="button" onClick={report}>
              {t("settings.report")}
            </button>
          </div>
        </Group>
      </div>
      {message && (
        <footer className={styles.status} role="status">
          {message}
        </footer>
      )}
    </section>
  );
}
