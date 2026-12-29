import { webviewInfo } from "./_tauri";
import { emitTo } from "@tauri-apps/api/event";

declare global {
  interface Window {
    __SEELEN_LIVENESS_PING__?: () => void;
  }
}

// Invoked directly from Rust via webview.eval() so WebView reloads/recreations
// never leave stale Tauri EventManager callback IDs behind.
window.__SEELEN_LIVENESS_PING__ = () => {
  void emitTo(webviewInfo.rawLabel, "internal::liveness-pong");
};
