<script lang="ts">
  import { invoke, SeelenCommand } from "@seelen-ui/lib";
  import { SeelenWegMode, WegPinnedItemsVisibility } from "@seelen-ui/lib/types";
  import { DragDropProvider, DragOverlay } from "@dnd-kit/svelte";
  import { move } from "@dnd-kit/helpers";
  import { onDestroy } from "svelte";
  import { BackgroundByLayers } from "libs/ui/svelte/components/BackgroundByLayers";
  import { t } from "../i18n/index.ts";
  import { dockState, listToGroups } from "../state/items.svelte.ts";
  import { settingsState } from "../state/settings.svelte.ts";
  import { systemState } from "../state/system.svelte.ts";
  import { getWindowsForItem, windowsState } from "../state/windows.svelte.ts";
  import { dockShouldBeHidden, setDockIsDraggingItem } from "../state/hidden.svelte.ts";
  import { getSeelenWegMenu } from "../dockMenu.ts";
  import { createDragDropManager } from "libs/ui/dnd.ts";
  import { getDockIconGrowth, stepMagnificationValue } from "../magnification.ts";
  import type { SwItem } from "../types.ts";
  import DockItemsGroup from "./DockItemsGroup.svelte";
  import WegItemSwitch from "./WegItemSwitch.svelte";

  // Workaround for https://github.com/clauderic/dnd-kit/issues/2112
  const manager = createDragDropManager();
  onDestroy(() => manager.destroy());

  const settings = $derived(settingsState.value as any);
  const isHorizontal = $derived(settings?.position === "Top" || settings?.position === "Bottom");
  let itemsContainer: HTMLDivElement;
  let pointer: { x: number; y: number } | null = null;
  let magnificationFrame: number | null = null;
  let lastTickTime: number | null = null;
  let currentGrowths = new Map<HTMLElement, number>();
  let restingOffsets = new Map<HTMLElement, number>();

  function resetMagnificationImmediate() {
    pointer = null;
    lastTickTime = null;
    if (magnificationFrame !== null) {
      cancelAnimationFrame(magnificationFrame);
      magnificationFrame = null;
    }
    for (const item of currentGrowths.keys()) {
      item.style.removeProperty("--weg-icon-growth");
    }
    currentGrowths.clear();
    restingOffsets.clear();
  }

  function containerAnchor(rect: DOMRect): number {
    if (settings?.mode === SeelenWegMode.FullWidth) {
      return isHorizontal ? rect.left : rect.top;
    }
    return isHorizontal ? (rect.left + rect.right) / 2 : (rect.top + rect.bottom) / 2;
  }

  function tickMagnification(timestamp: number) {
    magnificationFrame = null;
    const dtMs = lastTickTime === null ? 16.6667 : timestamp - lastTickTime;
    lastTickTime = timestamp;

    const maxGrowth = Number(getComputedStyle(itemsContainer).getPropertyValue("--weg-icon-magnification"));
    if (!(maxGrowth > 0)) {
      resetMagnificationImmediate();
      return;
    }

    const candidates = Array.from(
      itemsContainer.querySelectorAll<HTMLElement>(
        ".weg-items .weg-item-drag-container:not([data-unmounting]) [data-magnifiable]",
      ),
    );
    const candidateSet = new Set(candidates);
    const containerRect = itemsContainer.getBoundingClientRect();
    const anchor = containerAnchor(containerRect);

    // Snapshot resting centers relative to the container anchor when idle so
    // slot expansion never feeds back into the pointer distance calculation.
    if (currentGrowths.size === 0 || restingOffsets.size === 0) {
      restingOffsets.clear();
      for (const item of candidates) {
        const rect = item.getBoundingClientRect();
        const center = isHorizontal ? rect.left + rect.width / 2 : rect.top + rect.height / 2;
        restingOffsets.set(item, center - anchor);
      }
    } else {
      for (const item of candidates) {
        if (!restingOffsets.has(item)) {
          const rect = item.getBoundingClientRect();
          const center = isHorizontal ? rect.left + rect.width / 2 : rect.top + rect.height / 2;
          restingOffsets.set(item, center - anchor);
        }
      }
      for (const item of Array.from(restingOffsets.keys())) {
        if (!candidateSet.has(item)) {
          restingOffsets.delete(item);
        }
      }
    }

    const { size, spaceBetweenItems } = settingsState.value;
    const radius = 2.6 * (size + spaceBetweenItems);
    const targets = new Map<HTMLElement, number>();
    if (pointer) {
      const cursor = isHorizontal ? pointer.x : pointer.y;
      for (const item of candidates) {
        const offset = restingOffsets.get(item);
        if (offset === undefined) continue;
        const center = anchor + offset;
        const growth = getDockIconGrowth(cursor - center, radius, maxGrowth);
        if (growth > 0) targets.set(item, growth);
      }
    }

    const tracked = new Set<HTMLElement>([
      ...currentGrowths.keys(),
      ...targets.keys(),
    ]);
    const nextGrowths = new Map<HTMLElement, number>();
    let needsMoreFrames = false;

    for (const item of tracked) {
      if (!candidateSet.has(item)) {
        item.style.removeProperty("--weg-icon-growth");
        continue;
      }
      const prev = currentGrowths.get(item) ?? 0;
      const target = targets.get(item) ?? 0;
      const next = stepMagnificationValue(prev, target, dtMs);
      if (next !== target) {
        needsMoreFrames = true;
      }
      if (next > 0) {
        nextGrowths.set(item, next);
        item.style.setProperty("--weg-icon-growth", String(next));
      } else {
        item.style.removeProperty("--weg-icon-growth");
      }
    }

    currentGrowths = nextGrowths;
    if (needsMoreFrames) {
      magnificationFrame = requestAnimationFrame(tickMagnification);
    } else {
      lastTickTime = null;
      if (!pointer && currentGrowths.size === 0) {
        restingOffsets.clear();
      }
    }
  }

  function scheduleMagnification() {
    if (magnificationFrame === null) {
      magnificationFrame = requestAnimationFrame(tickMagnification);
    }
  }

  function releaseMagnification() {
    pointer = null;
    if (currentGrowths.size > 0) {
      scheduleMagnification();
    } else {
      lastTickTime = null;
      restingOffsets.clear();
    }
  }

  function handlePointerMove(event: PointerEvent) {
    if (event.pointerType !== "mouse" || event.buttons !== 0) return;
    pointer = { x: event.clientX, y: event.clientY };
    scheduleMagnification();
  }

  onDestroy(resetMagnificationImmediate);

  function isItemVisible(item: SwItem): boolean {
    const pinnedVisibility = settings?.pinnedItemsVisibility as WegPinnedItemsVisibility;
    const monitor = systemState.currentMonitor;
    const showPinned = pinnedVisibility === WegPinnedItemsVisibility.Always || monitor.isPrimary;

    if (item.type !== "AppOrFile") {
      return showPinned;
    }
    if (item.pinned && showPinned) {
      return true;
    }
    return getWindowsForItem(item as any, windowsState.dockWindows).length > 0;
  }

  // splits the flat items array (left..., left-separator, center..., right-separator, ...right)
  // into their three groups, same as the toolbar does
  const groupedItems = $derived(listToGroups(dockState.items, true));
  const visibleGroupedItems = $derived.by(() => ({
    left: groupedItems.left.filter(isItemVisible),
    center: groupedItems.center.filter(isItemVisible),
    right: groupedItems.right.filter(isItemVisible),
  }));

  const isEmpty = $derived(
    [
      ...visibleGroupedItems.left,
      ...visibleGroupedItems.center,
      ...visibleGroupedItems.right,
    ].filter((c) => c.type !== "Separator").length === 0,
  );

  const itemIndexById = $derived.by(() => {
    const map = new Map<string, number>();
    dockState.items.forEach((item, i) => map.set(item.id, i));
    return map;
  });

  function onContextMenu(e: MouseEvent) {
    const alignX = settingsState.popupAlignX;
    const alignY = settingsState.popupAlignY;
    const cursor = { x: e.clientX, y: e.clientY };
    invoke(SeelenCommand.TriggerContextMenu, {
      menu: { ...getSeelenWegMenu($t, cursor), alignX, alignY },
      forwardTo: null,
    });
  }

  function handleDragOver(event: any) {
    const temp = dockState.items.map((item) => item.id);
    const newIds = move(temp, event);
    dockState.items = newIds.map((id) => dockState.items.find((item) => item.id === id)!);
  }

  function handleDragStart() {
    resetMagnificationImmediate();
    setDockIsDraggingItem(true);
  }

  function handleDragEnd() {
    setDockIsDraggingItem(false);
  }
</script>

<div
  role="toolbar"
  tabindex="0"
  data-has-margin={!!settings?.margin}
  data-size={settings?.mode === SeelenWegMode.FullWidth ? "full-width" : "min-content"}
  class="taskbar {settingsState.position.toLowerCase()}"
  class:horizontal={isHorizontal}
  class:vertical={!isHorizontal}
  class:hidden={dockShouldBeHidden.value}
  oncontextmenu={onContextMenu}
>
  <BackgroundByLayers />
  <div class="weg-items-container" bind:this={itemsContainer} onscroll={scheduleMagnification}>
    <DragDropProvider
      {manager}
      onDragStart={handleDragStart}
      onDragOver={handleDragOver}
      onDragEnd={handleDragEnd}
    >
      <div
        class="weg-items"
        role="presentation"
        onpointermove={handlePointerMove}
        onpointerleave={releaseMagnification}
        onpointercancel={releaseMagnification}
        onpointerdown={resetMagnificationImmediate}
      >
        {#if isEmpty}
          <span class="weg-empty-state-label">{$t("weg.empty")}</span>
        {:else}
          <DockItemsGroup id="left" items={visibleGroupedItems.left} {itemIndexById} />
          <DockItemsGroup id="center" items={visibleGroupedItems.center} {itemIndexById} />
          <DockItemsGroup id="right" items={visibleGroupedItems.right} {itemIndexById} />
        {/if}
      </div>

      <DragOverlay>
        {#snippet children(source)}
          {@const overlayItem = dockState.items.find((c) => c.id === source.id)}
          {#if overlayItem}
            <WegItemSwitch item={overlayItem} isOverlay />
          {/if}
        {/snippet}
      </DragOverlay>
    </DragDropProvider>
  </div>
</div>
