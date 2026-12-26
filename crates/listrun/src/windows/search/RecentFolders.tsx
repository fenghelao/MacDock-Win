import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { SearchGlyph } from "../../app/components/Icons";
import { IndexProgress } from "../../app/components/IndexProgress";
import type { IndexStatus } from "../../app/hooks/useIndexStatus";
import { noIndexMatchesKey } from "../../app/hooks/useIndexStatus";
import { useI18n } from "../../app/stores/settingsStore";
import type { IndexLocation } from "../settings/settingsTypes";
import type { RecentRequest } from "./recentFolderModel";
import { filterFolders } from "./recentFolderModel";
import type { SearchResult } from "./searchTypes";
import { SEARCH_RESULT_LIMIT } from "./searchTypes";
import { useSearchWindowSize } from "./useSearchWindowSize";
import type { ContextTarget } from "./ResultContextMenu";
import { ResultContextMenu } from "./ResultContextMenu";
import styles from "./SearchWindow.module.css";

interface RecentFoldersProps {
  request: RecentRequest;
  onDone: () => void;
  indexStatus: IndexStatus;
  revision: string;
  locations: IndexLocation[];
  onSettings: () => void;
}

export function RecentFolders({
  request,
  onDone,
  indexStatus,
  revision,
  locations,
  onSettings,
}: RecentFoldersProps) {
  const t = useI18n();
  const [query, setQuery] = useState("");
  const [selectedIndex, setSelectedIndex] = useState(0);
  const [composing, setComposing] = useState(false);
  const recent = filterFolders(request.folders, query);
  const forDialog = request.target.kind === "dialog";
  const [response, setResponse] = useState<
    {
      key: string;
      results: SearchResult[];
      failed: boolean;
    } | null
  >(null);
  const [actionError, setActionError] = useState(false);
  const [context, setContext] = useState<(ContextTarget & { query: string }) | null>(null);
  const requestKey = JSON.stringify([query, revision, forDialog]);
  const searching = Boolean(query.trim() && response?.key !== requestKey);
  const indexed = query.trim() && response?.key === requestKey ? response.results : [];
  const recentPaths = new Set(recent.map((folder) => folder.path.toLowerCase()));
  const visible = [
    ...recent.map((folder) => ({
      path: folder.path,
      name: folder.path,
      kind: "directory",
      id: null,
      count: folder.open_count,
    })),
    ...indexed
      .filter((result) => !recentPaths.has(result.path.toLowerCase()))
      .map((result) => ({ ...result, count: null })),
  ].slice(0, SEARCH_RESULT_LIMIT);
  const selectedRow = useRef<HTMLLIElement>(null);
  useSearchWindowSize(visible.length);
  const selectedPath = visible[selectedIndex]?.path;
  useEffect(() => {
    selectedRow.current?.scrollIntoView?.({ block: "nearest" });
  }, [selectedIndex, selectedPath]);

  useEffect(() => {
    if (!query.trim() || composing) return;
    let active = true;
    const timer = window.setTimeout(() => {
      void Promise.all([
        invoke<SearchResult[]>("search_files", {
          query,
          limit: SEARCH_RESULT_LIMIT,
          directoriesOnly: forDialog,
        }),
        forDialog ? Promise.resolve([]) : invoke<SearchResult[]>("search_apps", { query, limit: 4 }),
      ])
        .then(([files, apps]) => {
          if (active) {
            setResponse({
              key: requestKey,
              results: [...files, ...apps]
                .sort((a, b) => b.score - a.score)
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
  }, [query, requestKey, forDialog, composing]);

  const open = (folder: (typeof visible)[number] | undefined) => {
    if (!folder) return;
    setActionError(false);
    const action = folder.kind === "directory"
      ? invoke("quick_switch_open_recent", { path: folder.path })
      : folder.kind === "app"
      ? invoke("launch_app", { itemId: folder.id })
      : invoke("execute_item_action", { itemId: folder.id, action: "reveal_in_explorer" });
    void action
      .then(() => {
        if (folder.kind !== "directory") {
          void invoke("quick_switch_cancel_recent").catch(() => undefined);
        }
        onDone();
      })
      .catch(() => setActionError(true));
  };

  const cancel = () => {
    void invoke("quick_switch_cancel_recent").catch(() => undefined);
    onDone();
  };

  const showContext = (index: number, x: number, y: number) => {
    const folder = visible[index];
    if (!folder) return;
    setSelectedIndex(index);
    setContext({
      path: folder.path,
      name: folder.name,
      x,
      y,
      query,
      open: () => {
        if (folder.kind === "file") {
          void invoke("execute_path_action", { path: folder.path, action: "launch" }).catch(() => setActionError(true));
        } else open(folder);
      },
    });
  };

  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (composing || event.isComposing || event.keyCode === 229) return;
    if (event.key === "Escape") {
      event.preventDefault();
      cancel();
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      setSelectedIndex((index) => Math.min(index + 1, Math.max(0, visible.length - 1)));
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
      open(visible[selectedIndex]);
    }
  };

  return (
    <>
      <div className={styles.searchRow}>
        <label className={`ios-search-field ${styles.field}`}>
          <SearchGlyph />
          <input
            className={styles.input}
            type="text"
            aria-label={t("recent.filter")}
            placeholder={forDialog ? t("recent.placeholderDialog") : t("recent.placeholderExplorer")}
            autoFocus
            spellcheck={false}
            value={query}
            onChange={(event) => {
              setContext(null);
              setSelectedIndex(0);
              setQuery(event.currentTarget.value);
            }}
            onKeyDown={handleKeyDown}
            onCompositionStart={() => setComposing(true)}
            onCompositionEnd={(event) => {
              setComposing(false);
              setQuery(event.currentTarget.value);
            }}
          />
        </label>
        <button className="ios-button-plain" type="button" onClick={onSettings}>
          {t("search.settings")}
        </button>
      </div>
      <div className={styles.content}>
        <IndexProgress status={indexStatus} compact />
        <div className={styles.metaRow}>
          <small
            className={styles.queryState}
            title={locations
              .filter((location) => location.enabled)
              .map((location) => location.path)
              .join("、")}
          >
            {t("search.scope", {
              paths: locations
                .filter((location) => location.enabled)
                .map((location) => location.path)
                .join("、") || t("search.noDirectories"),
            })}
          </small>
          {query.trim() && (
            <div className={styles.queryState} role="status" aria-live="polite">
              {searching
                ? t("search.searching")
                : response?.failed
                ? t("search.failed")
                : visible.length
                ? t("search.completed", { count: visible.length })
                : t(noIndexMatchesKey(indexStatus))}
            </div>
          )}
        </div>
        {actionError && <small role="alert">{t("search.actionFailed")}</small>}
        <ul
          className={styles.results}
          role="listbox"
          aria-label={query.trim() ? t("search.results") : t("recent.list")}
        >
          {!query.trim() && visible.length === 0 && <li className={styles.result}>{t("recent.empty")}</li>}
          {visible.map((folder, index) => (
            <li
              ref={index === selectedIndex ? selectedRow : undefined}
              className={index === selectedIndex ? styles.selected : styles.result}
              key={folder.path}
              role="option"
              aria-selected={index === selectedIndex}
              onMouseDown={(event) => {
                if (event.button !== 0) return;
                event.preventDefault();
                open(folder);
              }}
              onContextMenu={(event) => {
                event.preventDefault();
                showContext(index, event.clientX, event.clientY);
              }}
            >
              <span className={styles.resultText} title={folder.path}>
                <span className={styles.resultName}>
                  {folder.id === null
                    ? folder.path
                      .replace(/[/\\]+$/, "")
                      .split(/[/\\]/)
                      .pop() || folder.path
                    : folder.name}
                </span>
                <small>{folder.path}</small>
              </span>
              {folder.count !== null && <small>{t("recent.count", { count: folder.count })}</small>}
            </li>
          ))}
        </ul>
      </div>
      {context?.query === query && (
        <ResultContextMenu
          target={context}
          onClose={() => {
            setContext(null);
            document.querySelector<HTMLInputElement>("main input")?.focus();
          }}
        />
      )}
    </>
  );
}
