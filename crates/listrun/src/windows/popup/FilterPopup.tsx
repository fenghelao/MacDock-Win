import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useRef, useState } from "react";
import { FileGlyph, FolderGlyph, SearchGlyph } from "../../app/components/Icons";
import { IndexProgress } from "../../app/components/IndexProgress";
import { noIndexMatchesKey, useIndexStatus } from "../../app/hooks/useIndexStatus";
import { useI18n, useLiveSettings } from "../../app/stores/settingsStore";
import type { Filtered, FilterRow, PartialResults, SeedPayload, SessionInfo } from "./filterPopupModel";
import {
  activateMode,
  appendSeed,
  FILTER_OPEN_EVENT,
  FILTER_RESULTS_EVENT,
  FILTER_SEED_EVENT,
  FILTER_SESSION_EVENT,
  flattenRows,
  highlightSegments,
  keyHints,
  moveSelection,
  QUERY_DEBOUNCE_MS,
  showsFolderSection,
  WARNING_NOTICES,
} from "./filterPopupModel";
import styles from "./FilterPopup.module.css";

function isSession(value: unknown): value is SessionInfo {
  return Boolean(value && typeof value === "object" && "session" in value);
}

function isSeed(value: unknown): value is SeedPayload {
  return Boolean(value && typeof value === "object" && "session" in value && "text" in value);
}

/**
 * M4.1 / M4.2 filter popup, shared by Explorer and file dialogs. Typing
 * happens here, in our own window, so IME composition is structurally safe:
 * no query runs while a composition is open, and IME Enter/arrow keys never
 * activate a row. Opened by typing (M4.3), the search box starts with the
 * typed key(s) and filters at once.
 */
export function FilterPopup() {
  useLiveSettings();
  const t = useI18n();
  const { status: indexStatus, revision } = useIndexStatus();
  const [session, setSession] = useState<SessionInfo | null>(null);
  const [query, setQuery] = useState("");
  const [result, setResult] = useState<Filtered | null>(null);
  // The query the shown result answers (the input may already be ahead).
  const [resultQuery, setResultQuery] = useState("");
  const [globalLoading, setGlobalLoading] = useState(false);
  const [completedRequest, setCompletedRequest] = useState<{ key: string; failed: boolean } | null>(
    null,
  );
  const [selected, setSelected] = useState(0);
  const [composing, setComposing] = useState(false);
  const generation = useRef(0);
  const input = useRef<HTMLInputElement>(null);
  // Session the seed events belong to (read inside a long-lived listener).
  const sessionRef = useRef<number | null>(null);
  const queryRef = useRef(query);
  useEffect(() => {
    queryRef.current = query;
  }, [query]);
  const partialGeneration = useRef(0);
  const completedGeneration = useRef(0);
  const visibleResult = resultQuery === query ? result : null;
  const rows = flattenRows(visibleResult);
  const sessionId = session?.session;
  const loading = session?.loading;
  const requestKey = JSON.stringify([sessionId, loading, query, revision]);
  const pending = Boolean(session && !composing && completedRequest?.key !== requestKey);
  const failed = completedRequest?.key === requestKey && completedRequest.failed;

  const start = useCallback((info: SessionInfo) => {
    generation.current = 0;
    partialGeneration.current = 0;
    completedGeneration.current = 0;
    sessionRef.current = info.session;
    setSession(info);
    setQuery(info.seed ?? "");
    setResult(null);
    setResultQuery("");
    setGlobalLoading(false);
    setCompletedRequest(null);
    setSelected(0);
    setComposing(false);
    input.current?.focus();
  }, []);

  useEffect(() => {
    let active = true;
    const stops: (() => void)[] = [];
    const keep = (stop: () => void) => {
      if (active) stops.push(stop);
      else stop();
    };
    const subscribe = (name: string, handler: (info: SessionInfo) => void) => {
      listen<SessionInfo>(name, (event) => {
        if (isSession(event.payload)) handler(event.payload);
      })
        .then(keep)
        .catch(() => undefined);
    };
    subscribe(FILTER_OPEN_EVENT, start);
    subscribe(
      FILTER_SESSION_EVENT,
      (info) => setSession((current) => (current && current.session === info.session ? info : current)),
    );
    listen<SeedPayload>(FILTER_SEED_EVENT, (event) => {
      const seed = event.payload;
      if (isSeed(seed) && seed.session === sessionRef.current) {
        setQuery((query) => appendSeed(query, seed.text));
      }
    })
      .then(keep)
      .catch(() => undefined);
    listen<PartialResults>(FILTER_RESULTS_EVENT, (event) => {
      const partial = event.payload;
      if (
        partial.session !== sessionRef.current ||
        partial.query !== queryRef.current ||
        partial.result.generation !== generation.current ||
        partial.result.generation <= completedGeneration.current
      ) {
        return;
      }
      partialGeneration.current = partial.result.generation;
      setResult(partial.result);
      setResultQuery(partial.query);
      setGlobalLoading(true);
      setSelected(0);
    })
      .then(keep)
      .catch(() => undefined);
    void invoke<SessionInfo | null>("explorer_filter_state")
      .then((info) => {
        if (active && isSession(info)) start(info);
      })
      .catch(() => undefined);
    return () => {
      active = false;
      stops.forEach((stop) => stop());
    };
  }, [start]);

  // Debounced, generation-tagged queries; a late answer to an older
  // generation is dropped here and refused by the backend gate.
  useEffect(() => {
    if (sessionId === undefined || composing) return;
    let active = true;
    const timer = window.setTimeout(() => {
      generation.current += 1;
      const current = generation.current;
      void invoke<Filtered | null>("explorer_filter_query", {
        session: sessionId,
        generation: current,
        query,
      })
        .then((filtered) => {
          if (active && filtered && filtered.generation === generation.current) {
            completedGeneration.current = current;
            setResult(filtered);
            setResultQuery(query);
            setGlobalLoading(false);
            setCompletedRequest({ key: requestKey, failed: false });
            if (partialGeneration.current !== current) setSelected(0);
          } else if (active && !filtered) {
            setGlobalLoading(false);
            setCompletedRequest({ key: requestKey, failed: true });
          }
        })
        .catch(() => {
          if (active) {
            completedGeneration.current = current;
            setGlobalLoading(false);
            setCompletedRequest({ key: requestKey, failed: true });
          }
        });
    }, QUERY_DEBOUNCE_MS);
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [sessionId, loading, query, composing, requestKey]);

  const selectedKey = rows[selected]?.key;
  useEffect(() => {
    if (!selectedKey) return;
    document.getElementById(`filter-row-${selectedKey}`)?.scrollIntoView?.({ block: "nearest" });
  }, [selectedKey]);

  const activate = (row: FilterRow | undefined, mode: ReturnType<typeof activateMode>) => {
    if (!row || !session) return;
    void invoke("explorer_filter_activate", { session: session.session, key: row.key, mode }).catch(
      () => undefined,
    );
    sessionRef.current = null;
    setSession(null);
  };

  const close = () => {
    if (session) {
      void invoke("explorer_filter_close", { session: session.session }).catch(() => undefined);
    }
    sessionRef.current = null;
    setSession(null);
  };

  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    // Keys that belong to an open IME composition never drive the popup.
    if (composing || event.isComposing || event.keyCode === 229) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setSelected((index) => moveSelection(index, 1, rows.length));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setSelected((index) => moveSelection(index, -1, rows.length));
    } else if (event.key === "Enter") {
      event.preventDefault();
      activate(rows[selected], activateMode(event));
    } else if (event.key === "Escape") {
      event.preventDefault();
      close();
    }
  };

  const showFolder = showsFolderSection(session);
  const hasQuery = query.trim().length > 0;

  const renderRow = (row: FilterRow, index: number) => (
    <div
      id={`filter-row-${row.key}`}
      key={row.key}
      className={index === selected ? styles.selected : styles.row}
      role="option"
      aria-selected={index === selected}
      onMouseEnter={() => setSelected(index)}
      onMouseDown={(event) => {
        event.preventDefault();
        activate(row, activateMode(event));
      }}
    >
      <span className={styles.icon} title={row.is_folder ? t("popup.folder") : t("popup.file")}>
        {row.is_folder ? <FolderGlyph /> : <FileGlyph />}
      </span>
      <span className={styles.text}>
        <span className={styles.name}>
          {highlightSegments(row.name, row.positions).map((segment, part) =>
            segment.hit ? <mark key={part}>{segment.text}</mark> : <span key={part}>{segment.text}</span>
          )}
        </span>
        {row.detail && <small className={styles.detail}>{row.detail}</small>}
      </span>
    </div>
  );

  const folderRows = visibleResult?.folder ?? [];
  const globalRows = visibleResult?.global ?? [];
  const hidden = (visibleResult?.folder_total ?? 0) - folderRows.length;

  return (
    <main className={styles.popup}>
      <header className={styles.header}>
        <label className="ios-search-field">
          <SearchGlyph />
          <input
            ref={input}
            type="text"
            aria-label={t("popup.aria")}
            placeholder={session?.folder_name
              ? t("popup.placeholder", { folder: session.folder_name })
              : t("popup.placeholderGlobal")}
            autoFocus
            spellcheck={false}
            autoComplete="off"
            value={query}
            onChange={(event) => setQuery(event.currentTarget.value)}
            onCompositionStart={() => setComposing(true)}
            onCompositionEnd={(event) => {
              setComposing(false);
              setQuery(event.currentTarget.value);
            }}
            onKeyDown={handleKeyDown}
          />
        </label>
        {session?.folder_path && (
          <small className={styles.location} title={session.folder_path}>
            {session.folder_path}
          </small>
        )}
      </header>
      {session && (
        <div className={styles.indexProgress}>
          <IndexProgress status={indexStatus} />
        </div>
      )}

      {session?.notices.map((code) => (
        <p
          key={code}
          className={WARNING_NOTICES.includes(code) ? styles.warning : styles.notice}
          role="status"
        >
          {t(`notice.${code}`)}
        </p>
      ))}

      <div className={styles.list} role="listbox" aria-label={t("popup.results")}>
        {showFolder && (
          <section role="group" aria-label={t("popup.folderSection")}>
            <h2 className={styles.sectionTitle}>
              {t("popup.folderSection")}
              {visibleResult && <span className={styles.count}>{visibleResult.folder_total}</span>}
            </h2>
            <div className={styles.card}>
              {failed && folderRows.length === 0
                ? (
                  <p className={styles.empty} role="status">
                    {t("search.failed")}
                  </p>
                )
                : (session?.loading || (pending && !visibleResult)) && folderRows.length === 0
                ? <p className={styles.empty}>{t("popup.loading")}</p>
                : folderRows.length === 0 && visibleResult
                ? <p className={styles.empty}>{t("popup.noFolderMatches")}</p>
                : (
                  folderRows.map((row, index) => renderRow(row, index))
                )}
              {hidden > 0 && <p className={styles.more}>{t("popup.more", { count: hidden })}</p>}
            </div>
          </section>
        )}
        {hasQuery && (
          <section role="group" aria-label={t("popup.globalSection")}>
            <h2 className={styles.sectionTitle}>
              {t("popup.globalSection")}
              <span className={styles.count}>{globalRows.length}</span>
            </h2>
            <div className={styles.card}>
              {failed || (!pending && visibleResult?.global_error)
                ? (
                  <p className={styles.empty} role="status">
                    {t("search.failed")}
                  </p>
                )
                : globalLoading || pending
                ? (
                  <p className={styles.empty} role="status">
                    {t("popup.searchingGlobal")}
                  </p>
                )
                : globalRows.length === 0
                ? (
                  <p className={styles.empty} role="status">
                    {t(noIndexMatchesKey(indexStatus))}
                  </p>
                )
                : (
                  globalRows.map((row, index) => renderRow(row, folderRows.length + index))
                )}
            </div>
          </section>
        )}
      </div>

      <footer className={styles.footer}>
        {keyHints(session).map((hint) => <span key={hint}>{t(hint)}</span>)}
        <span>{t("popup.hint.close")}</span>
      </footer>
    </main>
  );
}
