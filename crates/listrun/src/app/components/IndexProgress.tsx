import type { IndexStatus } from "../hooks/useIndexStatus";
import { useI18n } from "../stores/settingsStore";
import styles from "./IndexProgress.module.css";

export function IndexProgress({
  status,
  compact = false,
}: {
  status: IndexStatus;
  compact?: boolean;
}) {
  const t = useI18n();
  const busy = ["starting", "scanning", "indexing"].includes(status.state);
  const determinate = status.state === "indexing" && status.total_count !== null && status.total_count > 0;
  const label = status.state === "unavailable"
    ? t("index.unavailable")
    : status.state === "starting"
    ? t("index.starting")
    : status.state === "scanning"
    ? t("index.scanning", { count: status.scanned_count.toLocaleString() })
    : status.state === "indexing"
    ? t("index.indexing", {
      done: status.processed_count.toLocaleString(),
      total: (status.total_count ?? 0).toLocaleString(),
      percent: status.total_count ? Math.floor((status.processed_count * 100) / status.total_count) : 0,
    })
    : status.state === "idle"
    ? t("index.idle")
    : status.is_complete
    ? t("index.ready", { count: status.indexed_count.toLocaleString() })
    : t(compact ? "index.incompleteCompact" : "index.incomplete", {
      count: status.indexed_count.toLocaleString(),
    });
  return (
    <div
      className={`${styles.status} ${compact ? styles.compact : ""}`}
      role="status"
      aria-live="polite"
    >
      <span title={status.current_directory ?? label}>{label}</span>
      {busy && (
        <progress
          aria-label={t("index.progress")}
          max={determinate ? status.total_count! : undefined}
          value={determinate ? status.processed_count : undefined}
        />
      )}
      {!compact && busy && status.total_locations > 0 && (
        <small>
          {t("index.locations", {
            done: status.completed_locations,
            total: status.total_locations,
          })}
        </small>
      )}
      {!compact && busy && status.current_directory && (
        <small className={styles.directory} title={status.current_directory}>
          {status.current_directory}
        </small>
      )}
      {compact && status.last_error
        ? (
          <details className={styles.errorDetails}>
            <summary>{t("index.errorDetails")}</summary>
            <small>{status.last_error}</small>
          </details>
        )
        : (
          status.last_error && (
            <small className={styles.directory} title={status.last_error}>
              {status.last_error}
            </small>
          )
        )}
    </div>
  );
}
