import type { SysTrayIcon } from "@seelen-ui/lib/types";
import type { AppOrFileWegItem } from "./types.ts";

type TrayIcon = Pick<
  SysTrayIcon,
  "sessionId" | "executablePath" | "windowHandle" | "uid" | "callbackMessage" | "isVisible"
>;

function normalizeWindowsPath(path: string): string {
  const normalized = path.replaceAll("/", "\\").toLowerCase();
  if (normalized.startsWith("\\\\?\\unc\\")) return `\\\\${normalized.slice(8)}`;
  if (normalized.startsWith("\\\\?\\")) return normalized.slice(4);
  return normalized;
}

export function getDockTrayExecutable(item: Pick<AppOrFileWegItem, "path" | "umid" | "relaunch">): string | undefined {
  // An explicit app ID or launch argument can select a distinct profile or instance of the same executable.
  if (item.umid || item.relaunch?.args?.length) return undefined;
  const path = normalizeWindowsPath(item.relaunch?.command ?? item.path);
  const absoluteExecutable = /^(?:[a-z]:\\|\\\\[^\\]+\\[^\\]+\\).+\.exe$/;
  return absoluteExecutable.test(path) ? path : undefined;
}

export function findDockTrayIcon(executable: string, icons: readonly TrayIcon[]): TrayIcon | undefined {
  const candidates = icons.filter((icon) =>
    icon.isVisible && icon.windowHandle != null && icon.uid != null && !!icon.callbackMessage
  );
  const exact = candidates.find((icon) => normalizeWindowsPath(icon.executablePath) === executable);
  if (exact) return exact;

  // Some launchers start the same executable name under the installation's app directory.
  const separator = executable.lastIndexOf("\\");
  const appExecutable = `${executable.slice(0, separator)}\\app\\${executable.slice(separator + 1)}`;
  return candidates.find((icon) => normalizeWindowsPath(icon.executablePath) === appExecutable);
}
