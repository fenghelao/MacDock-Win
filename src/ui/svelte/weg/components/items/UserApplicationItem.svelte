<script lang="ts">
  import { invoke, SeelenCommand } from "@seelen-ui/lib";
  import { type UserAppWindow, WegMiddleClickAction, WindowAttention } from "@seelen-ui/lib/types";
  import { FileIcon } from "libs/ui/svelte/components/Icon/index.ts";
  import { t } from "../../i18n/index.ts";
  import type { AppOrFileWegItem } from "../../types.ts";
  import { settingsState } from "../../state/settings.svelte.ts";
  import { focused, windowsState } from "../../state/windows.svelte.ts";
  import { getUserApplicationContextMenu, launchItem, openDockItem } from "../../appMenu.ts";
  import { hoverPreviewDelay, onHoverPreviewItemLeave, triggerPreviewWidget } from "../../previewWidget.ts";
  import { CssHandled } from "libs/ui/svelte/utils/animations.ts";
  import { getBadge } from "../../state/badge.svelte.ts";
  import Icon from "libs/ui/svelte/components/Icon/Icon.svelte";
  import { onDestroy } from "svelte";

  interface Props {
    item: AppOrFileWegItem;
    windows: UserAppWindow[];
    badgeWindows?: UserAppWindow[];
    runningInBackground?: boolean;
    trayFlashing?: boolean;
  }

  let { item, windows, badgeWindows, runningInBackground = false, trayFlashing = false }: Props = $props();

  const settings = $derived(settingsState.value as any);

  const badge = $derived(getBadge(item, badgeWindows ?? windows, trayFlashing));

  const itemLabel = $derived(
    settings?.showWindowTitle && windows.length ? windows[0]!.title : null,
  );
  const isFocused = $derived(windows.some((w) => w.id === focused.value?.id));
  const isFlashing = $derived(
    trayFlashing || windows.some((w) => w.attention === WindowAttention.Flashing),
  );
  const needsAttention = $derived(
    isFlashing || windows.some((w) => w.attention === WindowAttention.Highlighted),
  );

  let itemEl: HTMLDivElement | null = $state(null);
  let hoverTimer: ReturnType<typeof setTimeout> | undefined;
  let isLaunching = $state(false);
  let stopBounceOnLand = false;
  let launchTimer: ReturnType<typeof setTimeout> | undefined;
  let isAttentionBouncing = $state(false);
  let wasFlashing = false;
  let attentionTimer: ReturnType<typeof setTimeout> | undefined;

  function clearLaunchBounce() {
    clearTimeout(launchTimer);
    launchTimer = undefined;
    isLaunching = false;
    stopBounceOnLand = false;
  }

  function clearAttentionBounce() {
    clearTimeout(attentionTimer);
    attentionTimer = undefined;
    isAttentionBouncing = false;
  }

  $effect(() => {
    if (isLaunching && (windows.length > 0 || runningInBackground)) {
      stopBounceOnLand = true;
    }
  });

  $effect(() => {
    if (isFlashing && !wasFlashing && !isFocused && !isLaunching) {
      clearTimeout(attentionTimer);
      isAttentionBouncing = true;
      attentionTimer = setTimeout(clearAttentionBounce, 1600);
    } else if ((isFocused || !needsAttention) && isAttentionBouncing) {
      clearAttentionBounce();
    }
    wasFlashing = isFlashing;
  });

  function cancelHover() {
    clearTimeout(hoverTimer);
  }
  function onPointerEnter(e: PointerEvent) {
    cancelHover();
    if (e.pointerType !== "mouse" || windows.length === 0 || e.buttons !== 0) return;
    hoverTimer = setTimeout(() => {
      if (itemEl && windows.length > 0) triggerPreviewWidget(itemEl, windows, true).catch(console.error);
    }, hoverPreviewDelay());
  }
  function onPointerLeave() {
    cancelHover();
    if (itemEl) onHoverPreviewItemLeave(itemEl);
  }
  onDestroy(() => {
    cancelHover();
    clearLaunchBounce();
    clearAttentionBounce();
  });

  function onClick() {
    cancelHover();
    if (windows.length > 1) {
      triggerPreviewWidget(itemEl!, windows);
      return;
    }

    const win = windows[0];
    if (!win) {
      const wasStopped = windows.length === 0 && !runningInBackground;
      openDockItem(item)
        .then((launched) => {
          if (launched && wasStopped && windows.length === 0 && !runningInBackground) {
            clearTimeout(launchTimer);
            stopBounceOnLand = false;
            isLaunching = true;
            launchTimer = setTimeout(clearLaunchBounce, 2200);
          }
        })
        .catch(console.error);
    } else {
      invoke(SeelenCommand.WegToggleWindowState, {
        id: win.id,
        wasFocused: windowsState.delayedFocused?.id === win.id,
      });
    }
  }

  function onAuxClick(e: MouseEvent) {
    if (e.button !== 1) return;
    if (settings?.middleClickAction === WegMiddleClickAction.OpenNewInstance) {
      launchItem(item, false);
    } else {
      const win = windows[0];
      if (win) invoke(SeelenCommand.WegCloseApp, { id: win.id });
    }
  }

  function onContextMenu(e: MouseEvent) {
    e.stopPropagation();
    const alignX = settingsState.popupAlignX;
    const alignY = settingsState.popupAlignY;
    invoke(SeelenCommand.TriggerContextMenu, {
      menu: { ...getUserApplicationContextMenu($t, item, windows), alignX, alignY },
      forwardTo: null,
    });
  }
</script>

<div
  bind:this={itemEl}
  role="menu"
  tabindex="0"
  class="weg-item-overlay"
  onpointerenter={onPointerEnter}
  onpointerleave={onPointerLeave}
  onpointerdown={cancelHover}
>
  <div
    role="menuitem"
    tabindex="0"
    class="weg-item"
    aria-label={badge?.type === "count"
    ? $t("weg.badge_count", { "0": itemLabel ?? item.displayName, "1": String(badge.count) })
    : badge?.type === "dot"
    ? $t("weg.badge_dot", { "0": itemLabel ?? item.displayName })
    : undefined}
    data-magnifiable={itemLabel ? undefined : ""}
    data-launching={isLaunching ? "" : undefined}
    data-attention-bounce={isAttentionBouncing && !isLaunching ? "" : undefined}
    data-tooltip={windows.length ? undefined : item.displayName}
    data-tooltip-origin-y={settingsState.tooltipOrigin.y}
    data-tooltip-origin-x={settingsState.tooltipOrigin.x}
    data-tooltip-align-x={settingsState.popupAlignX}
    data-tooltip-align-y={settingsState.popupAlignY}
    onclick={onClick}
    onauxclick={onAuxClick}
    oncontextmenu={onContextMenu}
    onanimationiteration={(e) => {
      if (e.animationName === "weg-launch-bounce" && stopBounceOnLand) clearLaunchBounce();
    }}
    onanimationend={(e) => {
      if (e.animationName === "weg-attention-bounce") clearAttentionBounce();
      else clearLaunchBounce();
    }}
    onkeypress={() => {}}
  >
    <FileIcon class="weg-item-icon" path={item.relaunch?.icon || item.path} umid={item.umid} />
    {#if itemLabel}
      <div class="weg-item-title">{itemLabel}</div>
    {/if}

    {#if needsAttention}
      <div
        class="weg-item-attention-indicator"
        class:weg-item-attention-indicator-flashing={isFlashing}
      >
      </div>
    {/if}
  </div>

  {#if badge}
    <div class="weg-item-badge" data-kind={badge.type} transition:CssHandled aria-hidden="true">
      {#if badge.type === "count"}
        {badge.count > 99 ? "99+" : badge.count}
      {:else if badge.type === "color"}
        <div class="weg-item-badge-color" style:background-color={badge.color}></div>
      {:else if badge.type === "icon"}
        <Icon name={badge.name} />
      {:else if badge.type === "image"}
        <img src={badge.src} alt="" />
      {/if}
    </div>
  {/if}

  {#if settings?.showInstanceCounter && windows.length > 1}
    <div class="weg-item-instance-counter-badge" transition:CssHandled>
      {windows.length}
    </div>
  {/if}

  <div
    class="weg-item-open-sign"
    class:weg-item-open-sign-active={windows.length > 0 || runningInBackground}
    class:weg-item-open-sign-focused={isFocused}
    class:weg-item-open-sign-attention={needsAttention}
    aria-hidden="true"
  >
  </div>
</div>

<style>
  .weg-item-badge-color {
    width: 100%;
    height: 100%;
  }
</style>
