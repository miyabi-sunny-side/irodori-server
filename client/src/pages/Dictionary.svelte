<script lang="ts">
  import { onMount } from "svelte";
  import { api, ApiError, type DictionaryEntry } from "../lib/api";
  import Icon from "../lib/Icon.svelte";

  let entries = $state<DictionaryEntry[]>([]);
  let word = $state("");
  let reading = $state("");
  let previewInput = $state("");
  let previewOutput = $state("");
  let error = $state("");
  let message = $state("");

  onMount(() => {
    void load();
  });

  async function load() {
    try {
      const res = await api.dictionary();
      entries = res.entries ?? [];
    } catch (err) {
      error =
        err instanceof ApiError ? err.message : "辞書を読み込めませんでした。";
    }
  }

  async function submit(event: Event) {
    event.preventDefault();
    error = "";
    message = "";
    try {
      const res = await api.putDictionary(word, reading);
      entries = res.entries;
      message = res.message;
      word = "";
      reading = "";
    } catch (err) {
      error = err instanceof ApiError ? err.message : "登録できませんでした。";
    }
  }

  async function remove(target: string) {
    error = "";
    const res = await api.deleteDictionary(target);
    entries = res.entries;
    message = res.message;
  }

  async function runPreview() {
    const res = await api.previewDictionary(previewInput, true);
    previewOutput = res.text;
  }
</script>

<div class="dict-layout">
  <section class="card" aria-label="読み方の登録">
    <h2>読み方を登録</h2>
    <form class="dict-form" onsubmit={submit}>
      <label class="field">
        <span>単語</span>
        <input
          type="text"
          bind:value={word}
          required
          placeholder="例: MioTTS"
        />
      </label>
      <label class="field">
        <span>読み方</span>
        <input
          type="text"
          bind:value={reading}
          required
          placeholder="例: みおてぃーてぃーえす"
        />
      </label>
      {#if error}
        <p class="alert" role="alert">{error}</p>
      {/if}
      {#if message}
        <p class="notice" role="status">{message}</p>
      {/if}
      <button type="submit" class="primary">登録</button>
    </form>

    <details class="preview-box">
      <summary>適用プレビュー</summary>
      <textarea
        rows="2"
        bind:value={previewInput}
        placeholder="変換を試す文章を入力..."></textarea>
      <button type="button" onclick={runPreview}>変換結果を見る</button>
      {#if previewOutput}
        <p class="preview-out">{previewOutput}</p>
      {/if}
    </details>
  </section>

  <section class="card" aria-label="登録済み一覧">
    <h2>登録済み <span class="muted tabular">({entries.length})</span></h2>
    {#if entries.length === 0}
      <p class="muted">まだ単語は登録されていません。</p>
    {:else}
      <ul class="entry-list">
        {#each entries as entry (entry.word)}
          <li>
            <span class="entry-word">{entry.word}</span>
            <span class="muted">{entry.reading}</span>
            <button
              type="button"
              class="icon-btn"
              aria-label={`${entry.word} を削除`}
              onclick={() => remove(entry.word)}
            >
              <Icon name="trash" size={14} />
            </button>
          </li>
        {/each}
      </ul>
    {/if}
  </section>
</div>

<style lang="sass">
  .dict-layout
    display: grid
    grid-template-columns: 360px minmax(0, 1fr)
    gap: var(--sp-4)
    align-items: start

  h2
    margin: 0 0 var(--sp-3)
    font-size: var(--fs-md)

  .dict-form
    display: flex
    flex-direction: column
    gap: var(--sp-3)

  .field
    display: flex
    flex-direction: column
    gap: 4px
    font-size: var(--fs-sm)

  .notice
    margin: 0
    font-size: var(--fs-sm)
    color: var(--c-accent-ink)

  .preview-box
    margin-top: var(--sp-4)
    border-top: 1px solid var(--c-border-subtle)
    padding-top: var(--sp-3)
    display: flex
    flex-direction: column
    gap: 8px

  .preview-box summary
    font-size: var(--fs-sm)
    color: var(--c-muted)
    cursor: pointer

  .preview-out
    margin: 0
    padding: 8px
    background: var(--c-wash-base)
    border-radius: var(--radius-sm)
    font-size: var(--fs-sm)

  .entry-list
    list-style: none
    margin: 0
    padding: 0
    display: flex
    flex-direction: column
    gap: 4px

  .entry-list li
    display: grid
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) auto
    align-items: center
    gap: var(--sp-2)
    padding: 6px 8px
    border-radius: var(--radius-sm)
    background: var(--c-wash-base)

  .entry-word
    font-weight: 500

  @media (max-width: 1023px)
    .dict-layout
      grid-template-columns: minmax(0, 1fr)
</style>
