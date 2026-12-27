<script lang="ts">
  import { t } from "./i18n";
  import { invoke, SeelenCommand, Widget } from "@seelen-ui/lib";
  import StartMenuBody from "./components/layout/StartMenuBody.svelte";
  import StartMenuFooter from "./components/layout/StartMenuFooter.svelte";
  import { globalState } from "./state/mod.svelte";
  import { searchState } from "./state/search.svelte";
  import { StartDisplayMode, StartView } from "./constants";
  import { createInputKeyDownHandler } from "./keyboard-navigation";

  let inputElement: HTMLInputElement;
  let viewBeforeSearch = $state<StartView>(StartView.Favorites);
  let wasSearching = false;

  // Detect and manage query prefix
  const queryPrefix = $derived.by(() => {
    const query = searchState.searchQuery.trim();
    const match = query.match(/^(apps|files|settings|web):/i);
    return match ? match[1]?.toLowerCase() || "" : "";
  });

  function handlePrefixChange(newPrefix: string) {
    const query = searchState.searchQuery.trim();
    const match = query.match(/^(apps|files|settings|web):/i);
    const search = match ? query.slice(match[0].length).trim() : query;

    if (newPrefix) {
      searchState.searchQuery = `${newPrefix}:${search ? " " + search : ""}`;
    } else {
      searchState.searchQuery = search;
    }

    inputElement.focus();
  }

  function handleDocKeyDown(event: KeyboardEvent) {
    if (document.querySelector("dialog[open]")) {
      return;
    }

    if (event.key === "Escape") {
      event.preventDefault();
      if (searchState.searchQuery.length > 0) {
        searchState.searchQuery = "";
        inputElement?.focus();
      } else {
        Widget.self.hide();
      }
      return;
    }

    // Type anywhere inside Launchpad to start searching immediately.
    if (
      !event.ctrlKey &&
      !event.metaKey &&
      !event.altKey &&
      !event.isComposing &&
      event.key.length === 1 &&
      !(
        event.target instanceof HTMLInputElement ||
        event.target instanceof HTMLTextAreaElement ||
        event.target instanceof HTMLSelectElement
      )
    ) {
      inputElement?.focus();
    }
  }

  function handleBackdropClick(event: MouseEvent) {
    if (event.button !== 0 || document.querySelector("dialog[open]")) {
      return;
    }
    if (
      event.target instanceof Element &&
      !event.target.closest("button, input, select, a, dialog, .app, .folder, .apps-menu-footer")
    ) {
      Widget.self.hide();
    }
  }

  const handleInputKeyDown = createInputKeyDownHandler({
    onEnter: (_event) => {
      // Check for web: prefix
      const query = searchState.searchQuery.trim();
      const webPrefixMatch = query.match(/^web:/i);

      if (webPrefixMatch) {
        Widget.self.hide();
        const searchQuery = query.slice(4).trim();
        const encodedQuery = encodeURIComponent(searchQuery);
        invoke(SeelenCommand.OpenFile, {
          path: `https://www.google.com/search?q=${encodedQuery}`,
        });
        return true;
      }

      return false;
    },
  });

  // reset state when menu is shown
  $effect(() => {
    if (globalState.version) {
      searchState.searchQuery = "";
      inputElement.focus();
    }
  });

  // Searching switches to the all-apps view and restores the previous view when cleared.
  $effect(() => {
    const isSearching = searchState.searchQuery.length > 0;
    if (isSearching && !wasSearching) {
      viewBeforeSearch = globalState.view;
      globalState.view = StartView.All;
    } else if (!isSearching && wasSearching) {
      globalState.view = viewBeforeSearch;
    }
    wasSearching = isSearching;
  });

  $effect(() => {
    Widget.self.ready({ show: false });
  });
</script>

<svelte:window onkeydown={handleDocKeyDown} />
<div
  class="apps-menu"
  role="presentation"
  data-fullscreen={globalState.displayMode === StartDisplayMode.Fullscreen}
  onclick={handleBackdropClick}
>
  <div class="apps-menu-header">
    <input
      bind:this={inputElement}
      bind:value={searchState.searchQuery}
      type="search"
      data-skin="transparent"
      placeholder={$t("applications")}
      onkeydown={handleInputKeyDown}
    />

    {#if searchState.searchQuery}
      <select
        data-skin="default"
        value={queryPrefix}
        onchange={(e) => handlePrefixChange(e.currentTarget.value)}
      >
        <option value="">{$t("query.all")}</option>
        <option value="apps">{$t("query.apps")}</option>
        <option value="files">{$t("query.files")}</option>
        <option value="settings">{$t("query.settings")}</option>
        <option value="web">{$t("query.web")}</option>
      </select>
    {/if}

    <button
      data-skin="default"
      onclick={() => {
        globalState.view = globalState.view === StartView.Favorites ? StartView.All : StartView.Favorites;
        searchState.searchQuery = "";
      }}
    >
      {#if globalState.view === StartView.Favorites}
        {$t("all")}
      {:else}
        {$t("back")}
      {/if}
    </button>
  </div>

  <StartMenuBody />
  <StartMenuFooter />
</div>
