import { type AppNotification, BadgeGlyph, type UserAppWindow, WindowAttention } from "@seelen-ui/lib/types";

type BadgeWindow = Pick<
  UserAppWindow,
  "attention" | "badgeIconPath" | "badgeUpdatedAt" | "badgeValue" | "lastForegroundAt" | "umid"
>;
type Notification = Pick<AppNotification, "appUmid" | "date">;

export type DockBadge =
  | { type: "count"; count: number }
  | { type: "dot" }
  | { type: "glyph"; glyph: BadgeGlyph }
  | { type: "image"; path: string; updatedAt: number };

export function selectDockBadge(
  itemUmid: string | null,
  windows: readonly BadgeWindow[],
  notifications: readonly Notification[],
  trayAttention = false,
): DockBadge | null {
  const appIds = new Set<string>();
  if (itemUmid) appIds.add(itemUmid);
  let count = 0;
  let glyph: BadgeGlyph | undefined;
  let overlay: BadgeWindow | undefined;
  let lastForegroundAt = 0;
  let needsAttention = trayAttention;

  for (const window of windows) {
    if (window.umid) appIds.add(window.umid);
    lastForegroundAt = Math.max(lastForegroundAt, window.lastForegroundAt);
    needsAttention ||= window.attention === WindowAttention.Flashing ||
      window.attention === WindowAttention.Highlighted;
    if (window.badgeIconPath && window.badgeUpdatedAt > (overlay?.badgeUpdatedAt ?? 0)) {
      overlay = window;
    }

    const value = window.badgeValue;
    if (typeof value === "number") {
      count = Math.max(count, value);
    } else if (value === BadgeGlyph.NewMessage || value === BadgeGlyph.Attention || value === BadgeGlyph.Alert) {
      needsAttention = true;
    } else if (value && value !== BadgeGlyph.None && value !== BadgeGlyph.Unknown) {
      glyph ??= value;
    }
  }

  if (count > 0) return { type: "count", count };
  if (overlay?.badgeIconPath) return { type: "image", path: overlay.badgeIconPath, updatedAt: overlay.badgeUpdatedAt };
  if (
    needsAttention ||
    notifications.some((notification) => appIds.has(notification.appUmid) && notification.date > lastForegroundAt)
  ) {
    return { type: "dot" };
  }
  return glyph ? { type: "glyph", glyph } : null;
}
