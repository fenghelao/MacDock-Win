import { invoke, SeelenCommand, SeelenEvent, subscribe } from "@seelen-ui/lib";
import { lazyRune } from "libs/ui/svelte/utils";
import { createTrayFlashing } from "../../fancy-toolbar/state/trayFlashing.svelte.ts";
import { isDockTrayFlashing, isDockTrayRunning } from "../dockTray.ts";
import type { AppOrFileWegItem } from "../types.ts";

const trayIcons = lazyRune(() => invoke(SeelenCommand.GetSystemTrayIcons).catch((error) => {
  console.error(error);
  return [];
}));

await subscribe(SeelenEvent.SystemTrayChanged, trayIcons.setByPayload).catch(console.error);
await trayIcons.init();

let getFlashingIds: () => string[] = () => [];
$effect.root(() => {
  getFlashingIds = createTrayFlashing(() => trayIcons.value);
});

class DockTrayState {
  isRunning(item: AppOrFileWegItem): boolean {
    return isDockTrayRunning(item, trayIcons.value);
  }

  isFlashing(item: AppOrFileWegItem): boolean {
    const flashing = getFlashingIds();
    return flashing.length > 0 && isDockTrayFlashing(item, trayIcons.value, new Set(flashing));
  }
}

export const dockTrayState = new DockTrayState();
