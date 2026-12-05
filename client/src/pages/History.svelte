<script lang="ts">
  import { onMount } from "svelte";
  import { api, ApiError, type Generation } from "../lib/api";
  import Icon from "../lib/Icon.svelte";
  import { labelsState, playback } from "../lib/state.svelte";

  let items = $state<Generation[]>([]);
  let engineFilter = $state("");
  let favOnly = $state(false);
  let error = $state("");
  let playingId = $state<number | null>(null);
  let audioEl = $state<HTMLAudioElement | null>(null);

  let filtered = $derived(
    items.filter((g) => {
      if (
        labelsState.activeId &&
        labelsState.activeId !== "default" &&
        g.label_id &&
        g.label_id !== labelsState.activeId
      ) {
        return false;
      }
      if (engineFilter && (g.engine ?? "irodori") !== engineFilter) {
        return false;
      }
      if (favOnly && !g.favorite) return false;
      return true;
    }),
  );

  onMount(() => {
    void load();
    return () => stopAudio();
  });

  async function load() {
    error = "";
    try {
      const res = await api.generations();
      items = res.generations ?? [];
    } catch (err) {
      error =
        err instanceof ApiError ? err.message : "履歴を読み込めませんでした。";
    }
  }

  function playOrStop(g: Generation) {
    if (playingId === g.id) {
      stopAudio();
      return;
    }
    stopAudio();
    const el = new Audio(g.audio_url);
    el.volume = playback.volume;
    el.onended = () => {
      if (playingId === g.id) playingId = null;
    };
    audioEl = el;
    playingId = g.id;
    void el.play();
  }

  function stopAudio() {
    if (audioEl) {
      audioEl.pause();
      audioEl = null;
    }
    playingId = null;
  }

  async function toggleFav(g: Generation) {
    const updated = await api.setFavorite(g.id, !g.favorite);
    items = items.map((x) => (x.id === g.id ? updated : x));
  }

  async function remove(id: number) {
    await api.deleteGeneration(id);
    items = items.filter((x) => x.id !== id);
  }

  async function cleanup() {
    await api.cleanupGenerations();
    await load();
  }
</script>

<div class="history-wrap">
  <div class="filters">
    <select bind:value={engineFilter} aria-label="エンジンで絞り込み">
      <option value="">すべてのエンジン</option>
      <option value="irodori">Irodori-TTS</option>
      <option value="mio-tts">MioTTS</option>
    </select>
    <label class="fav-check">
      <input type="checkbox" bind:checked={favOnly} />
      <span>★ のみ</span>
    </label>
    <div class="spacer"></div>
    <button type="button" class="danger" onclick={cleanup}
      >未保存を一括整理</button
    >
  </div>

  {#if error}
    <p class="alert" role="alert">{error}</p>
  {/if}

  {#if filtered.length === 0}
    <p class="card muted">まだ生成した音声はありません。</p>
  {:else}
    <div class="gen-list">
      {#each filtered as g (g.id)}
        <article class="gen-row card">
          <button
            type="button"
            class="icon-btn"
            aria-label={playingId === g.id ? "停止" : "再生"}
            onclick={() => playOrStop(g)}
          >
            <Icon name={playingId === g.id ? "stop" : "play"} size={16} />
          </button>
          <div class="gen-body">
            <p class="gen-text">{g.text}</p>
            <div class="gen-meta">
              <span class="pill accent">{g.engine ?? "irodori"}</span>
              <span class="muted">{g.model}</span>
              {#if g.character}
                <span class="pill">{g.character}</span>
              {/if}
              <span class="muted tabular">#{g.id}</span>
            </div>
          </div>
          <div class="gen-ops">
            <button
              type="button"
              class="icon-btn"
              class:fav-on={g.favorite}
              aria-label="お気に入り"
              onclick={() => toggleFav(g)}
            >
              <Icon name="star" size={15} />
            </button>
            <a
              class="icon-link"
              href={`${g.audio_url}?download=1`}
              download
              aria-label="ダウンロード"
            >
              <Icon name="download" size={15} />
            </a>
            <button
              type="button"
              class="icon-btn"
              aria-label="削除"
              onclick={() => remove(g.id)}
            >
              <Icon name="trash" size={15} />
            </button>
          </div>
        </article>
      {/each}
    </div>
  {/if}
</div>

<style lang="sass">
  .history-wrap
    display: flex
    flex-direction: column
    gap: var(--sp-3)

  .filters
    display: flex
    align-items: center
    gap: var(--sp-3)
    flex-wrap: wrap

  .filters select
    width: auto
    min-width: 160px

  .fav-check
    display: inline-flex
    align-items: center
    gap: 6px
    font-size: var(--fs-sm)

  .spacer
    flex: 1

  .gen-list
    display: flex
    flex-direction: column
    gap: var(--sp-2)

  .gen-row
    display: flex
    align-items: center
    gap: var(--sp-3)
    padding: var(--sp-3)

  .gen-body
    min-width: 0
    flex: 1

  .gen-text
    margin: 0 0 4px
    word-break: break-word

  .gen-meta
    display: flex
    align-items: center
    gap: 8px
    flex-wrap: wrap
    font-size: var(--fs-xs)

  .gen-ops
    display: flex
    align-items: center
    gap: 4px

  .icon-link
    display: inline-flex
    align-items: center
    justify-content: center
    width: 34px
    height: 34px
    color: var(--c-muted)

  .fav-on
    color: var(--c-accent)
</style>
