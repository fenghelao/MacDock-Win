import type { AppOrFileWegItem } from "../types";
import { convertFileSrc } from "@tauri-apps/api/core";
import { invoke, SeelenCommand, SeelenEvent, subscribe } from "@seelen-ui/lib";
import { BadgeGlyph, type UserAppWindow } from "@seelen-ui/lib/types";
import type { IconName } from "libs/ui/icons";
import { lazyRune } from "libs/ui/svelte/utils";
import { selectDockBadge } from "./badge.ts";

const notifications = lazyRune(() => invoke(SeelenCommand.GetNotifications));
let notificationsLoaded = $state(false);

// Windows can delay the initial notification query past Dock startup.
void subscribe(SeelenEvent.Notifications, (event) => {
  notifications.setByPayload(event);
  notificationsLoaded = true;
})
  .catch(console.error)
  .then(() => notifications.init())
  .then(() => {
    notificationsLoaded = true;
  })
  .catch(console.error);

function getGlyphIconName(glyph: BadgeGlyph) {
  switch (glyph) {
    case BadgeGlyph.Activity:
      return "TbRefresh";
    case BadgeGlyph.Alarm:
      return "IoAlarm";
    case BadgeGlyph.Available:
      return "var(--color-green-400)";
    case BadgeGlyph.Away:
      return "var(--color-orange-400)";
    case BadgeGlyph.Busy:
      return "var(--color-red-400)";
    case BadgeGlyph.Error:
      return "IoClose";
    case BadgeGlyph.Paused:
      return "IoPause";
    case BadgeGlyph.Playing:
      return "IoPlay";
    case BadgeGlyph.Unavailable:
      return "IoBan";
    case BadgeGlyph.None:
    case BadgeGlyph.Unknown:
    case BadgeGlyph.Alert:
    case BadgeGlyph.Attention:
    case BadgeGlyph.NewMessage:
      return "";
  }
}

type Badge =
  | { type: "count"; count: number }
  | { type: "dot" }
  | { type: "color"; color: string }
  | { type: "icon"; name: IconName }
  | { type: "image"; src: string };

export function getBadge(
  item: AppOrFileWegItem,
  windows: UserAppWindow[],
  trayAttention = false,
): Badge | null {
  const badge = selectDockBadge(item.umid, windows, notificationsLoaded ? notifications.value : [], trayAttention);
  if (badge?.type === "glyph") {
    const iconName = getGlyphIconName(badge.glyph);
    if (iconName) {
      if (iconName.startsWith("var")) {
        return { type: "color", color: iconName };
      }
      return { type: "icon", name: iconName as IconName };
    }
  }

  if (badge?.type === "image") {
    return {
      type: "image",
      src: convertFileSrc(badge.path) + `?v=${badge.updatedAt}`,
    };
  }

  return badge?.type === "dot" || badge?.type === "count" ? badge : null;
}
