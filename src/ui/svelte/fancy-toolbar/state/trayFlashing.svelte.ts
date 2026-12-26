import type { SysTrayIcon } from "@seelen-ui/lib/types";
import { untrack } from "svelte";
import { SvelteMap } from "svelte/reactivity";

// Chat apps can leave the icon visible for about a second between blank frames.
const TRAY_FLASH_GRACE_MS = 2_000;

export function createTrayFlashing(getIcons: () => SysTrayIcon[] | undefined) {
  const timers = new SvelteMap<string, number>();
  let previousBlank = new Set<string>();

  $effect(() => {
    const icons = getIcons() ?? [];
    const visible = new Set<string>();
    const blank = new Set<string>();
    for (const icon of icons) {
      if (!icon.isVisible) continue;
      visible.add(icon.sessionId);
      if (icon.iconHandle === 0) blank.add(icon.sessionId);
    }

    untrack(() => {
      for (const [id, timer] of timers) {
        if (visible.has(id)) continue;
        window.clearTimeout(timer);
        timers.delete(id);
      }

      for (const id of blank) {
        if (previousBlank.has(id)) continue;
        window.clearTimeout(timers.get(id));
        timers.set(id, window.setTimeout(() => timers.delete(id), TRAY_FLASH_GRACE_MS));
      }
      previousBlank = blank;
    });
  });

  $effect(() => () => {
    for (const timer of timers.values()) window.clearTimeout(timer);
  });

  return () => [...timers.keys()];
}
