import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { useEffect, useRef, useState } from "react";
import { SearchGlyph } from "../../app/components/Icons";
import { IndexProgress } from "../../app/components/IndexProgress";
import { noIndexMatchesKey, useIndexStatus } from "../../app/hooks/useIndexStatus";
import { useSearchStore } from "../../app/stores/searchStore";
import { useI18n, useLiveSettings, useSettingsStore } from "../../app/stores/settingsStore";
import { SettingsPanel } from "../settings/SettingsPanel";
import type { IndexLocation } from "../settings/settingsTypes";
import { RecentFolders } from "./RecentFolders";
import type { RecentRequest } from "./recentFolderModel";
import type { SearchResult } from "./searchTypes";
import { SEARCH_RESULT_LIMIT } from "./searchTypes";
import { useSearchWindowSize } from "./useSearchWindowSize";
import type { ContextTarget } from "./ResultContextMenu";
import { ResultContextMenu } from "./ResultContextMenu";
import styles from "./SearchWindow.module.css";

export const RECENT_EVENT = "quick-switch:recent";
export const OPEN_SETTINGS_EVENT = "search:open-settings";

export function SearchWindow() {
  const settings = useLiveSettings();
  const setSettings = useSettingsStore((state) => state.setConfig);
  const t = useI18n();
  const query = useSearchStore((s) => s.query);
  const setQuery = useSearchStore((s) => s.setQuery);
  const [response, setResponse] = useState<
    {
      key: string;
      results: SearchResult[];
      failed: boolean;
    } | null
  >(null);
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [context, setContext] = useState<(ContextTarget & { query: string }) | null>(null);
  const { status: indexStatus, revision } = useIndexStatus();
  const [locations, setLocations] = useState<IndexLocation[]>([]);
  const [showSettings, setShowSettings] = useState(false);
  const [locationPath, setLocationPath] = useState("");
  const [locationError, setLocationError] = useState("");
  const [recent, setRecent] = useState<RecentRequest | null>(null);
  const [recentSequence, setRecentSequence] = useState(0);
  const requestKey = JSON.stringify([query, revision]);
  const searching = Boolean(query.trim() && response?.key !== requestKey);
  const visibleResults = query.trim() && response?.key === requestKey ? response.results : [];
  const selectedRow = useRef<HTMLLIElement>(null);
  useSearchWindowSize(visibleResults.length, !recent || showSettings, showSettings);
  const selectedId = visibleResults[selectedIndex]?.id;
  useEffect(() => {
    selectedRow.current?.scrollIntoView?.({ block: "nearest" });
  }, [selectedIndex, selectedId]);

  const refreshIndexState = () => {
    void invoke<IndexLocation[]>("list_index_locations")
      .then(setLocations)
      .catch(() => undefined);
  };

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    listen<RecentRequest>(RECENT_EVENT, (event) => {
      setShowSettings(false);
      setRecentSequence((sequence) => sequence + 1);
      setRecent(event.payload);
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
  }, []);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    listen(OPEN_SETTINGS_EVENT, () => {
      setContext(null);
      setRecent(null);
      setShowSettings(true);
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
  }, []);

  useEffect(() => {
    refreshIndexState();
    const timer = window.setInterval(refreshIndexState, 2000);
    return () => window.clearInterval(timer);
  }, []);

  useEffect(() => {
    if (!query.trim()) {
      return;
    }
    let active = true;
    const timer = window.setTimeout(() => {
      void Promise.all([
        invoke<SearchResult[]>("search_apps", { query, limit: 8 }),
        invoke<SearchResult[]>("search_files", { query, limit: SEARCH_RESULT_LIMIT }),
      ])
        .then(([apps, files]) => {
          if (active) {
            setResponse({
              key: requestKey,
              results: [...apps, ...files]
                .sort((left, right) => right.score - left.score)
                .slice(0, SEARCH_RESULT_LIMIT),
              failed: false,
            });
          }
        })
        .catch(() => {
          if (active) setResponse({ key: requestKey, results: [], failed: true });
        });
    }, 40);
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [query, requestKey]);

  const hideWindow = () => {
    void getCurrentWindow()
      .hide()
      .catch(() => undefined);
  };

  const launchSelected = () => {
    const selected = visibleResults[selectedIndex];
    if (!selected) return;
    if (selected.kind === "app") {
      void invoke("launch_app", { itemId: selected.id }).catch(() => undefined);
    } else {
      void invoke("execute_item_action", {
        itemId: selected.id,
        action: selected.kind === "directory" ? "launch" : "open_containing_directory",
      }).catch(() => undefined);
    }
  };

  const executeAction = (itemId: number, action: string) => {
    void invoke("execute_item_action", { itemId, action }).catch(() => undefined);
  };

  const showContext = (index: number, x: number, y: number) => {
    const result = visibleResults[index];
    if (!result) return;
    setSelectedIndex(index);
    setContext({
      path: result.path,
      name: result.name,
      x,
      y,
      query,
      open: () =>
        result.kind === "app"
          ? void invoke("launch_app", { itemId: result.id }).catch(() => undefined)
          : executeAction(result.id, "launch"),
    });
  };

  const addLocation = () => {
    const path = locationPath.trim();
    if (!path) return;
    setLocationError("");
    void invoke<number>("add_index_location", { path, excludePatterns: [] })
      .then(() => {
        setLocationPath("");
        refreshIndexState();
      })
      .catch(() => setLocationError(t("search.addFailed")));
  };

  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.isComposing) return;
    if (event.key === "Escape") {
      event.preventDefault();
      hideWindow();
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      setSelectedIndex((index) => Math.min(index + 1, Math.max(0, visibleResults.length - 1)));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setSelectedIndex((index) => Math.max(0, index - 1));
    } else if (
      event.key === "ContextMenu" ||
      (event.shiftKey && event.key === "F10") ||
      (event.key === "ArrowRight" &&
        !event.shiftKey &&
        !event.ctrlKey &&
        !event.altKey &&
        event.currentTarget.selectionStart === query.length &&
        event.currentTarget.selectionEnd === query.length)
    ) {
      const rect = selectedRow.current?.getBoundingClientRect();
      if (rect) {
        event.preventDefault();
        showContext(selectedIndex, rect.left + 24, rect.bottom);
      }
    } else if (event.key === "Enter") {
      event.preventDefault();
      launchSelected();
    }
  };

  return (
    <main className={styles.window} data-tauri-drag-region>
      {showSettings
        ? (
          <SettingsPanel
            config={settings}
            locations={locations}
            onClose={() => setShowSettings(false)}
            onConfigSaved={setSettings}
            onRefresh={refreshIndexState}
          />
        )
        : recent
        ? (
          <RecentFolders
            key={recentSequence}
            request={recent}
            onDone={() => setRecent(null)}
            indexStatus={indexStatus}
            revision={revision}
            locations={locations}
            onSettings={() => setShowSettings(true)}
          />
        )
        : (
          <>
            <div className={styles.searchRow} data-tauri-drag-region>
              <label className={`ios-search-field ${styles.field}`}>
                <SearchGlyph />
                <input
                  className={styles.input}
                  type="text"
                  placeholder={t("search.placeholder")}
                  aria-label={t("search.aria")}
                  autoFocus
                  spellcheck={false}
                  value={query}
                  onChange={(event) => {
                    setContext(null);
                    setSelectedIndex(0);
                    setQuery(event.currentTarget.value);
                  }}
                  onKeyDown={handleKeyDown}
                />
              </label>
              <button
                className="ios-button-plain"
                type="button"
                onClick={() => setShowSettings(true)}
              >
                {t("search.settings")}
              </button>
            </div>
            <div className={styles.content}>
              <IndexProgress status={indexStatus} compact />
              {query.trim() && (
                <div role="status" aria-live="polite" className={styles.queryState}>
                  {searching
                    ? t("search.searching")
                    : response?.failed
                    ? t("search.failed")
                    : visibleResults.length > 0
                    ? t("search.completed", { count: visibleResults.length })
                    : t(noIndexMatchesKey(indexStatus))}
                </div>
              )}
              {visibleResults.length > 0 && (
                <ul className={styles.results} role="listbox" aria-label={t("search.results")}>
                  {visibleResults.map((result, index) => (
                    <li
                      ref={index === selectedIndex ? selectedRow : undefined}
                      className={index === selectedIndex ? styles.selected : styles.result}
                      key={result.id}
                      role="option"
                      aria-selected={index === selectedIndex}
                      onMouseDown={(event) => {
                        if (event.button !== 0) return;
                        event.preventDefault();
                        setSelectedIndex(index);
                        if (result.kind === "app") {
                          void invoke("launch_app", { itemId: result.id }).catch(() => undefined);
                        } else {
                          executeAction(
                            result.id,
                            result.kind === "directory" ? "launch" : "open_containing_directory",
                          );
                        }
                      }}
                      onContextMenu={(event) => {
                        event.preventDefault();
                        showContext(index, event.clientX, event.clientY);
                      }}
                    >
                      <span className={styles.resultText} title={result.path}>
                        <span className={styles.resultName}>{result.name}</span>
                        <small>{result.path}</small>
                      </span>
                      {result.kind !== "app" && (
                        <span className={styles.actions}>
                          <button
                            type="button"
                            aria-label={t("search.copyPath", { name: result.name })}
                            onMouseDown={(event) => {
                              event.stopPropagation();
                              if (event.button !== 0) return;
                              event.preventDefault();
                              executeAction(result.id, "copy_path");
                            }}
                          >
                            {t("search.copy")}
                          </button>
                          <button
                            type="button"
                            aria-label={t("search.revealIn", { name: result.name })}
                            onMouseDown={(event) => {
                              event.stopPropagation();
                              if (event.button !== 0) {
                                return;
                              }
                              event.preventDefault();
                              executeAction(result.id, "reveal_in_explorer");
                            }}
                          >
                            {t("search.reveal")}
                          </button>
                        </span>
                      )}
                    </li>
                  ))}
                </ul>
              )}
              <details className={styles.indexDetails}>
                <summary>{t("search.indexDirectory")}</summary>
                <section className={styles.indexPanel} aria-label={t("search.indexPanel")}>
                  {locations.map((location) => (
                    <div className={styles.location} key={location.id}>
                      <small title={location.path}>
                        {location.enabled ? t("search.watching") : t("search.paused")} · {location.path}{" "}
                        ({location.indexed_count})
                      </small>
                      <button
                        className="ios-button-plain"
                        type="button"
                        onClick={() => {
                          void invoke("set_index_location_enabled", {
                            id: location.id,
                            enabled: !location.enabled,
                          })
                            .then(refreshIndexState)
                            .catch(() => undefined);
                        }}
                      >
                        {location.enabled ? t("search.pause") : t("search.resume")}
                      </button>
                    </div>
                  ))}
                  <div className={styles.locationForm}>
                    <input
                      aria-label={t("search.indexDirectory")}
                      value={locationPath}
                      placeholder={t("search.indexDirectoryPlaceholder")}
                      onChange={(event) => setLocationPath(event.currentTarget.value)}
                      onKeyDown={(event) => {
                        if (event.key === "Enter") addLocation();
                      }}
                    />
                    <button className="ios-button" type="button" onClick={addLocation}>
                      {t("search.addDirectory")}
                    </button>
                  </div>
                  {locationError && <small role="alert">{locationError}</small>}
                </section>
              </details>
            </div>
          </>
        )}
      {!recent && !showSettings && context?.query === query && (
        <ResultContextMenu
          target={context}
          onClose={() => {
            setContext(null);
            document.querySelector<HTMLInputElement>("main input")?.focus();
          }}
        />
      )}
    </main>
  );
}
