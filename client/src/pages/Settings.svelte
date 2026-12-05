<script lang="ts">
  import { onMount } from "svelte";
  import { api, ApiError } from "../lib/api";
  import {
    holdState,
    info,
    loadHold,
    loadInfo,
    playback,
    saveVolume,
  } from "../lib/state.svelte";

  let holdReason = $state("メンテナンス");
  let holdMinutes = $state("30");
  let notice = $state("");
  let error = $state("");

  onMount(() => {
    void loadInfo(true);
    void loadHold();
  });

  async function toggleHold() {
    error = "";
    notice = "";
    try {
      if (holdState.standing?.held) {
        await api.deleteHold();
        notice = "キューの一時停止を解除しました。";
      } else {
        const mins = Number(holdMinutes);
        await api.putHold(
          "webui",
          holdReason.trim() || "手動停止",
          Number.isFinite(mins) && mins > 0 ? mins : null,
        );
        notice = "キューを一時停止しました。";
      }
      await loadHold();
    } catch (err) {
      error =
        err instanceof ApiError
          ? err.message
          : "一時停止を切り替えられませんでした。";
    }
  }

  async function unloadEngine(engine?: string) {
    error = "";
    notice = "";
    try {
      const res = await api.unload(engine);
      notice = res.message;
    } catch (err) {
      error =
        err instanceof ApiError ? err.message : "VRAM を解放できませんでした。";
    }
  }
</script>

<div class="settings-grid">
  <section class="card">
    <h2>TTS エンジンと VRAM 管理</h2>
    <div class="engine-list">
      {#each info.value?.engines ?? [] as eng}
        <div class="engine-row">
          <div>
            <strong>{eng.label}</strong>
            <span
              class="pill"
              class:accent={eng.available}
              class:danger={!eng.available}
            >
              {eng.available ? "稼働中" : "停止"}
            </span>
            <p class="muted eng-sub tabular">
              モデル {eng.models.length} 件 / プリセット {eng.presets.length} 件
            </p>
          </div>
          <button
            type="button"
            disabled={!eng.available}
            onclick={() => unloadEngine(eng.id)}
          >
            VRAM 解放
          </button>
        </div>
      {/each}
    </div>
    <div class="section-foot">
      <button type="button" onclick={() => unloadEngine()}>
        全エンジンの VRAM を解放
      </button>
    </div>
  </section>

  <section class="card">
    <h2>生成キューの一時停止（Hold）</h2>
    <p class="muted">
      状態:
      <strong>{holdState.standing?.held ? "一時停止中" : "稼働中"}</strong>
      （実行中 <span class="tabular">{holdState.standing?.running ?? 0}</span> /
      待機 <span class="tabular">{holdState.standing?.queued ?? 0}</span>）
    </p>
    {#if !holdState.standing?.held}
      <div class="hold-fields">
        <label class="field">
          <span>理由</span>
          <input type="text" bind:value={holdReason} />
        </label>
        <label class="field">
          <span>自動解除（分・0で無期限）</span>
          <input type="number" min="0" max="1440" bind:value={holdMinutes} />
        </label>
      </div>
    {/if}
    <button
      type="button"
      class:primary={!holdState.standing?.held}
      onclick={toggleHold}
    >
      {holdState.standing?.held ? "キューを再開する" : "キューを一時停止する"}
    </button>
  </section>

  <section class="card">
    <h2>再生音量</h2>
    <label class="field">
      <span
        >音量 (<span class="tabular">{Math.round(playback.volume * 100)}%</span
        >)</span
      >
      <input
        type="range"
        min="0"
        max="1"
        step="0.05"
        value={playback.volume}
        oninput={(e) =>
          saveVolume(Number((e.currentTarget as HTMLInputElement).value))}
      />
    </label>
  </section>

  <section class="card">
    <h2>クレジット・利用条件</h2>
    <ul class="credit-list">
      <li>Irodori-TTS — Aratako / phasefield-audio</li>
      <li>MioTTS / MioCodec — Aratako</li>
      <li>voice-desk — 統合音声制作スタジオ（MIT License）</li>
    </ul>
  </section>

  {#if error}
    <p class="alert" role="alert">{error}</p>
  {/if}
  {#if notice}
    <p class="notice" role="status">{notice}</p>
  {/if}
</div>

<style lang="sass">
  .settings-grid
    display: grid
    grid-template-columns: repeat(auto-fit, minmax(320px, 1fr))
    gap: var(--sp-4)
    align-items: start

  h2
    margin: 0 0 var(--sp-3)
    font-size: var(--fs-md)

  .engine-list
    display: flex
    flex-direction: column
    gap: var(--sp-2)

  .engine-row
    display: flex
    align-items: center
    justify-content: space-between
    gap: var(--sp-3)
    padding: var(--sp-2) var(--sp-3)
    background: var(--c-wash-base)
    border-radius: var(--radius-sm)

  .eng-sub
    margin: 4px 0 0
    font-size: var(--fs-xs)

  .section-foot
    margin-top: var(--sp-3)

  .hold-fields
    display: grid
    grid-template-columns: 1fr 140px
    gap: var(--sp-2)
    margin-bottom: var(--sp-3)

  .field
    display: flex
    flex-direction: column
    gap: 4px
    font-size: var(--fs-sm)

  .credit-list
    margin: 0
    padding-left: 18px
    font-size: var(--fs-sm)
    color: var(--c-muted)
    display: flex
    flex-direction: column
    gap: 6px

  .notice
    margin: 0
    color: var(--c-accent-ink)
</style>
