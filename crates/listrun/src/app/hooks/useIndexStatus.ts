import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import type { MessageKey } from "../../i18n/messages";

export interface IndexStatus {
  state: string;
  indexed_count: number;
  last_error: string | null;
  is_complete: boolean;
  scanned_count: number;
  processed_count: number;
  total_count: number | null;
  current_directory: string | null;
  completed_locations: number;
  total_locations: number;
}

const initialStatus: IndexStatus = {
  state: "starting",
  indexed_count: 0,
  last_error: null,
  is_complete: false,
  scanned_count: 0,
  processed_count: 0,
  total_count: null,
  current_directory: null,
  completed_locations: 0,
  total_locations: 0,
};

export function noIndexMatchesKey(status: IndexStatus): MessageKey {
  if (status.state === "unavailable") return "search.unknownMatches";
  if (status.state === "idle") return "search.noActiveMatches";
  return status.is_complete ? "search.noMatches" : "search.incompleteMatches";
}

export function useIndexStatus() {
  const [status, setStatus] = useState(initialStatus);
  useEffect(() => {
    let active = true;
    let timer: number | undefined;
    const poll = async () => {
      try {
        const value = await invoke<Partial<IndexStatus>>("get_index_status");
        if (!value || typeof value.state !== "string") throw new Error("Invalid index status");
        if (active) {
          setStatus({
            ...initialStatus,
            ...value,
            is_complete: value.is_complete ?? (value.state === "watching" && !value.last_error),
          });
        }
      } catch {
        if (active) {
          setStatus((previous) => ({ ...previous, state: "unavailable", is_complete: false }));
        }
      }
      if (active) timer = window.setTimeout(() => void poll(), 500);
    };
    void poll();
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, []);
  // Refresh search after a committed directory scan, never on discovery ticks.
  const revision = `${status.indexed_count}:${status.completed_locations}:${status.is_complete}`;
  return { status, revision };
}
