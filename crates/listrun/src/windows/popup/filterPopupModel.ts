/** Data contract of the M4.1 / M4.2 filter popup (mirrors `explorer_filter.rs`). */

export type NoticeCode =
  | "elevated"
  | "virtual_folder"
  | "access_denied"
  | "ambiguous_tab"
  | "timeout"
  | "unavailable"
  | "truncated"
  | "folder_changed"
  | "not_selected"
  | "open_failed"
  | "item_gone"
  | "dialog_elevated"
  | "dialog_timeout"
  | "dialog_unavailable"
  | "listed_from_disk"
  | "no_folder_path"
  | "no_file_name_box"
  | "dialog_closed"
  | "dialog_write_failed";

/** Notices that warn about the target itself (shown highlighted). */
export const WARNING_NOTICES: NoticeCode[] = ["elevated", "dialog_elevated", "no_file_name_box"];

/** Which window the popup works for: Explorer (M4.1) or a file dialog (M4.2). */
export type TargetKind = "explorer" | "dialog";

export interface SessionInfo {
  session: number;
  target: TargetKind;
  loading: boolean;
  folder_name: string;
  folder_path: string | null;
  item_count: number;
  notices: NoticeCode[];
  /** Rows can be selected in Explorer / written into the dialog. */
  can_select: boolean;
  enter_action: "select" | "open";
  /** M4.3: key(s) typed into the target that opened the popup (prefills the search box). */
  seed?: string;
}

/** M4.3: keys typed into the target before the popup had the focus. */
export interface SeedPayload {
  session: number;
  text: string;
}

export interface FilterRow {
  key: string;
  section: "folder" | "global";
  name: string;
  detail: string;
  is_folder: boolean;
  /** Matched character (code point) positions in `name`. */
  positions: number[];
}

export interface Filtered {
  global_error?: string | null;
  generation: number;
  folder: FilterRow[];
  folder_total: number;
  global: FilterRow[];
}

export type ActivateMode = "primary" | "alternate" | "select_all";

export const FILTER_OPEN_EVENT = "explorer-filter:open";
export const FILTER_SESSION_EVENT = "explorer-filter:session";
export const FILTER_RESULTS_EVENT = "explorer-filter:results";

export interface PartialResults {
  session: number;
  query: string;
  result: Filtered;
}
export const FILTER_SEED_EVENT = "explorer-filter:seed";
/** Backspace typed before the popup had the focus. */
const BACKSPACE = "\u0008";
/** Debounce between keystrokes and a query (pitfall #12). */
export const QUERY_DEBOUNCE_MS = 60;

/** Rows in keyboard order: this folder first, then the whole disk. */
export function flattenRows(result: Filtered | null): FilterRow[] {
  return result ? [...result.folder, ...result.global] : [];
}

/** Splits `name` into highlighted and plain runs (positions count code points). */
export function highlightSegments(
  name: string,
  positions: number[],
): { text: string; hit: boolean }[] {
  const hits = new Set(positions);
  const segments: { text: string; hit: boolean }[] = [];
  Array.from(name).forEach((character, index) => {
    const hit = hits.has(index);
    const last = segments[segments.length - 1];
    if (last && last.hit === hit) last.text += character;
    else segments.push({ text: character, hit });
  });
  return segments;
}

/** Enter selects/opens; Ctrl+Enter does the other; Shift+Enter selects all matches. */
export function activateMode(event: {
  shiftKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
}): ActivateMode {
  if (event.shiftKey) return "select_all";
  if (event.ctrlKey || event.metaKey) return "alternate";
  return "primary";
}

type HintKey =
  | "popup.hint.select"
  | "popup.hint.open"
  | "popup.hint.altSelect"
  | "popup.hint.altOpen"
  | "popup.hint.selectAll"
  | "popup.hint.write"
  | "popup.hint.writeOnly"
  | "popup.hint.copy";

/** Footer hints (before "Esc"): what Enter and its modifiers do for this session. */
export function keyHints(session: SessionInfo | null): HintKey[] {
  const canSelect = session?.can_select ?? false;
  if (session?.target === "dialog") {
    return canSelect ? ["popup.hint.write", "popup.hint.writeOnly"] : ["popup.hint.copy"];
  }
  const open = session?.enter_action === "open";
  if (!canSelect) return ["popup.hint.open"];
  return open
    ? ["popup.hint.open", "popup.hint.altSelect", "popup.hint.selectAll"]
    : ["popup.hint.select", "popup.hint.altOpen", "popup.hint.selectAll"];
}

/** Whether the "this folder" section is shown (it may still be loading). */
export function showsFolderSection(session: SessionInfo | null): boolean {
  if (!session) return false;
  if (session.loading) return true;
  // A dialog without a readable list still takes whole-disk rows.
  return session.target === "dialog" ? session.item_count > 0 : session.can_select;
}

/** Applies typed seed text to the query; a backspace removes the last character. */
export function appendSeed(query: string, text: string): string {
  const characters = Array.from(query);
  for (const character of Array.from(text)) {
    if (character === BACKSPACE) characters.pop();
    else characters.push(character);
  }
  return characters.join("");
}

/** Moves the selection within `length` rows without wrapping. */
export function moveSelection(current: number, delta: number, length: number): number {
  if (length <= 0) return 0;
  return Math.min(Math.max(current + delta, 0), length - 1);
}
