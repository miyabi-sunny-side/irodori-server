<script lang="ts">
  import { onMount } from "svelte";
  import Shell from "./lib/Shell.svelte";
  import { initRouter, router } from "./lib/router.svelte";
  import { routes } from "./lib/routes";
  import {
    loadHold,
    loadInfo,
    loadLabels,
    loadVoices,
  } from "./lib/state.svelte";
  import Dictionary from "./pages/Dictionary.svelte";
  import History from "./pages/History.svelte";
  import Scripts from "./pages/Scripts.svelte";
  import Settings from "./pages/Settings.svelte";
  import Voices from "./pages/Voices.svelte";
  import Workbench from "./pages/Workbench.svelte";

  $effect(() => initRouter());

  onMount(() => {
    void loadInfo();
    void loadLabels();
    void loadHold();
    void loadVoices();
  });

  let title = $derived(routes[router.index]?.title ?? "試聴・比較");
</script>

<svelte:head>
  <title>{title} - voice-desk</title>
</svelte:head>

<Shell>
  {#if router.index === 1}
    <Scripts />
  {:else if router.index === 2}
    <Voices />
  {:else if router.index === 3}
    <Dictionary />
  {:else if router.index === 4}
    <History />
  {:else if router.index === 5}
    <Settings />
  {:else}
    <Workbench />
  {/if}
</Shell>
