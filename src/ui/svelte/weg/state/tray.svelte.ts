import { invoke, SeelenCommand, SeelenEvent, subscribe } from "@seelen-ui/lib";
import { lazyRune } from "libs/ui/svelte/utils";
import { isDockTrayRunning } from "../dockTray.ts";
import type { AppOrFileWegItem } from "../types.ts";

const trayIcons = lazyRune(() => invoke(SeelenCommand.GetSystemTrayIcons).catch((error) => {
  console.error(error);
  return [];
}));

await subscribe(SeelenEvent.SystemTrayChanged, trayIcons.setByPayload).catch(console.error);
await trayIcons.init();

class DockTrayState {
  isRunning(item: AppOrFileWegItem): boolean {
    return isDockTrayRunning(item, trayIcons.value);
  }
}

export const dockTrayState = new DockTrayState();
