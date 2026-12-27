<script lang="ts">
  import type { AppOrFileWegItem } from "../../types.ts";
  import { settingsState } from "../../state/settings.svelte.ts";
  import { dockTrayState } from "../../state/tray.svelte.ts";
  import { getWindowsForItem, interactables, windowsState } from "../../state/windows.svelte.ts";
  import UserApplicationItem from "./UserApplicationItem.svelte";

  interface Props {
    item: AppOrFileWegItem;
    isOverlay?: boolean;
  }

  let { item, isOverlay = false }: Props = $props();

  const windows = $derived(getWindowsForItem(item, windowsState.dockWindows));
  const allWindows = $derived(getWindowsForItem(item, interactables.value));
  const runningInBackground = $derived(
    windows.length === 0 && (dockTrayState.isRunning(item) || allWindows.length > 0),
  );
  const trayFlashing = $derived(dockTrayState.isFlashing(item));
  const settings = $derived(settingsState.value as any);
  const showAsSeparatedItems = $derived(settings?.splitWindows);
</script>

{#if showAsSeparatedItems && windows.length > 1}
  <div
    class="weg-split-items"
    style="display: flex; align-items: center; gap: {settings?.spaceBetweenItems ?? 0}px"
  >
    {#each windows as win (win.id)}
      <UserApplicationItem {item} windows={[win]} {trayFlashing} />
    {/each}
  </div>
{:else}
  <UserApplicationItem {item} {windows} badgeWindows={allWindows} {runningInBackground} {trayFlashing} />
{/if}
