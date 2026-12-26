import { FilterPopup } from "./windows/popup/FilterPopup";
import { SearchWindow } from "./windows/search/SearchWindow";
import { Toast } from "./windows/toast/Toast";

/** One bundle serves every window; the Tauri window label picks the view. */
export function WindowRoot({ label }: { label: string }) {
  if (label === "toast") return <Toast />;
  if (label === "popup") return <FilterPopup />;
  return <SearchWindow />;
}
