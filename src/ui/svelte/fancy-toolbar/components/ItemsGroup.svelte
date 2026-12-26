<script lang="ts">
  import type { ToolbarItem, ToolbarItem2 } from "@seelen-ui/lib/types";
  import { invoke, SeelenCommand } from "@seelen-ui/lib";
  import { Icon } from "libs/ui/svelte/components/Icon";
  import { t } from "../i18n/index.ts";
  import { settingsState } from "../state/settings.svelte.ts";
  import { plugins } from "../state/items.svelte.ts";
  import HostMonitorReadings from "./HostMonitorReadings.svelte";
  import SortableItem from "./SortableItem.svelte";

  interface Props {
    placement: string;
    items: ToolbarItem2[];
    itemIndexById: Map<string, number>;
    hostMonitorAnchor: string | undefined;
  }

  let { placement, items, itemIndexById, hostMonitorAnchor }: Props = $props();
  let lockFailed = $state(false);

  async function lockAndKeepAwake() {
    lockFailed = false;
    try {
      await invoke(SeelenCommand.LockAndKeepAwake);
    } catch (error) {
      lockFailed = true;
      console.error("Could not lock and keep the system awake", error);
    }
  }

  let entries = $derived.by(() => {
    const expanded: { pluginId?: string; index: number; item: ToolbarItem }[] = [];
    for (const entry of items) {
      if (typeof entry !== "string") {
        const index = itemIndexById.get(entry.id) ?? 0;
        expanded.push({ item: entry, index });
        continue;
      }

      const index = itemIndexById.get(entry) ?? 0;
      const plugin = plugins.value.find((p) => p.id === entry);
      if (plugin) {
        expanded.push({
          item: { ...(plugin.plugin as ToolbarItem), id: plugin.id },
          pluginId: plugin.id,
          index,
        });
      }
    }
    return expanded;
  });
</script>

<div class="ft-bar-container ft-bar-{placement}">
  {#each entries as entry (entry.item.id)}
    <SortableItem module={entry.item} index={entry.index} pluginId={entry.pluginId} {placement} />
    {#if hostMonitorAnchor && entry.pluginId === hostMonitorAnchor}
      <HostMonitorReadings />
    {/if}
  {/each}
  {#if placement === "right"}
    {@const label = $t(lockFailed ? "lock_screen.failed" : "lock_screen.keep_awake")}
    <button
      type="button"
      class="ft-bar-item"
      data-skin="transparent"
      aria-label={label}
      data-tooltip={label}
      data-tooltip-align-x="Center"
      data-tooltip-align-y={settingsState.popupAlignY}
      data-tooltip-origin-y={settingsState.tooltipY}
      onclick={lockAndKeepAwake}
    >
      <span class="ft-bar-item-content">
        <Icon iconName={lockFailed ? "IoAlertCircleOutline" : "IoLockClosedOutline"} />
      </span>
    </button>
  {/if}
</div>
