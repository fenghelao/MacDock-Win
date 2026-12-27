import type { SysTrayIcon, UserAppWindow } from "@seelen-ui/lib/types";
import type { AppOrFileWegItem } from "./types.ts";

type TrayIcon = Pick<
  SysTrayIcon,
  "sessionId" | "executablePath" | "windowHandle" | "uid" | "callbackMessage" | "isVisible"
>;
type DockAppIdentity = Pick<AppOrFileWegItem, "path" | "umid" | "relaunch">;
type DockWindowIdentity = Pick<UserAppWindow, "umid"> & {
  process: Pick<UserAppWindow["process"], "path">;
};

function normalizeWindowsPath(path: string): string {
  const normalized = path.replaceAll("/", "\\").toLowerCase();
  if (normalized.startsWith("\\\\?\\unc\\")) return `\\\\${normalized.slice(8)}`;
  if (normalized.startsWith("\\\\?\\")) return normalized.slice(4);
  return normalized;
}

export function getDockTrayExecutable(item: DockAppIdentity): string | undefined {
  // An explicit app ID or launch argument can select a distinct profile or instance of the same executable.
  if (item.umid || item.relaunch?.args?.length) return undefined;
  const path = normalizeWindowsPath(item.relaunch?.command ?? item.path);
  const absoluteExecutable = /^(?:[a-z]:\\|\\\\[^\\]+\\[^\\]+\\).+\.exe$/;
  return absoluteExecutable.test(path) ? path : undefined;
}

// Keep these installation layouts in sync with src/background/widgets/weg/cli.rs.
function getDockRuntimePaths(executable: string): string[] {
  const separator = executable.lastIndexOf("\\");
  const root = executable.slice(0, separator);
  const file = executable.slice(separator + 1);
  const paths = [root + "\\app\\" + file];
  const launcherSuffix = "launcher.exe";
  if (file.endsWith(launcherSuffix) && file.length > launcherSuffix.length) {
    paths.push(root + "\\main\\current_new\\" + file.slice(0, -launcherSuffix.length) + ".exe");
  }
  return paths;
}

export function createDockWindowMatcher(item: DockAppIdentity): (window: DockWindowIdentity) => boolean {
  const itemCommand = item.relaunch && normalizeWindowsPath(item.relaunch.command);
  const itemPath = normalizeWindowsPath(item.path);
  const executable = getDockTrayExecutable(item);
  const runtimePaths = executable ? getDockRuntimePaths(executable) : [];

  return (window) => {
    if (window.umid) return item.umid === window.umid;
    const winPath = normalizeWindowsPath(window.process.path ?? "");
    return winPath !== "" && (winPath === itemCommand || winPath === itemPath || runtimePaths.includes(winPath));
  };
}

function findMatchingTrayIcon(executable: string, candidates: readonly TrayIcon[]): TrayIcon | undefined {
  for (const path of [executable, ...getDockRuntimePaths(executable)]) {
    const candidate = candidates.find((icon) => normalizeWindowsPath(icon.executablePath) === path);
    if (candidate) return candidate;
  }
  return undefined;
}

function hasVisibleOwner(icon: TrayIcon): boolean {
  return icon.isVisible && icon.windowHandle != null;
}

export function findDockTrayIcon(executable: string, icons: readonly TrayIcon[]): TrayIcon | undefined {
  const clickable = icons.filter((icon) => hasVisibleOwner(icon) && icon.uid != null && !!icon.callbackMessage);
  return findMatchingTrayIcon(executable, clickable);
}

export function isDockTrayRunning(item: DockAppIdentity, icons: readonly TrayIcon[]): boolean {
  const executable = getDockTrayExecutable(item);
  return executable !== undefined && findMatchingTrayIcon(executable, icons.filter(hasVisibleOwner)) !== undefined;
}

export function isDockTrayFlashing(
  item: DockAppIdentity,
  icons: readonly TrayIcon[],
  flashingSessionIds: ReadonlySet<string>,
): boolean {
  if (flashingSessionIds.size === 0) return false;
  const executable = getDockTrayExecutable(item);
  if (!executable) return false;
  const candidates = new Set([executable, ...getDockRuntimePaths(executable)]);
  return icons.some(
    (icon) =>
      hasVisibleOwner(icon) &&
      flashingSessionIds.has(icon.sessionId) &&
      candidates.has(normalizeWindowsPath(icon.executablePath)),
  );
}
