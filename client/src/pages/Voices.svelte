<script lang="ts">
  import { onMount } from "svelte";
  import {
    api,
    ApiError,
    type Generation,
    type ReferenceAudio,
    type Voice,
  } from "../lib/api";
  import Icon from "../lib/Icon.svelte";
  import {
    info,
    loadInfo,
    loadVoices,
    playback,
    voicesState,
  } from "../lib/state.svelte";

  let engineTab = $state<"irodori" | "mio-tts">("irodori");
  let name = $state("");
  let model = $state("Aratako/Irodori-TTS-v4.1-Small");
  let caption = $state("");
  let mioMode = $state<"reference" | "preset">("reference");
  let presetId = $state("jp_female");
  let sourceKind = $state<"upload" | "generation">("generation");
  let selectedGenId = $state("");
  let selectedRefId = $state("");
  let generations = $state<Generation[]>([]);
  let references = $state<ReferenceAudio[]>([]);
  let mioPresets = $state<string[]>([]);
  let mioCustomPresets = $state<string[]>([]);
  let newPresetId = $state("");
  let error = $state("");
  let notice = $state("");
  let busy = $state(false);
  let playingKey = $state<string | null>(null);
  let audioEl = $state<HTMLAudioElement | null>(null);

  let irodoriModels = $derived(
    info.value?.engines?.find((e) => e.id === "irodori")?.models ??
      info.value?.models ??
      [],
  );
  let mioModels = $derived(
    info.value?.engines?.find((e) => e.id === "mio-tts")?.models ?? [],
  );

  onMount(() => {
    void loadAll();
    return () => stopAudio();
  });

  async function loadAll() {
    await Promise.all([loadInfo(), loadVoices(), loadSources(), loadPresets()]);
  }

  async function loadSources() {
    try {
      const [g, r] = await Promise.all([api.generations(), api.references()]);
      generations = g.generations ?? [];
      references = r.references ?? [];
      if (!selectedGenId && generations.length > 0) {
        selectedGenId = String(generations[0].id);
      }
      if (!selectedRefId && references.length > 0) {
        selectedRefId = String(references[0].id);
      }
    } catch {
      // Ignore optional source errors.
    }
  }

  async function loadPresets() {
    try {
      const res = await api.mioPresets();
      mioPresets = res.presets ?? [];
      mioCustomPresets = res.custom ?? [];
      if (mioPresets.length > 0 && !mioPresets.includes(presetId)) {
        presetId = mioPresets[0];
      }
    } catch {
      // MioTTS may not be enabled.
    }
  }

  function switchEngine(next: "irodori" | "mio-tts") {
    engineTab = next;
    error = "";
    notice = "";
    if (next === "irodori" && irodoriModels.length > 0) {
      model = irodoriModels[0].id;
    } else if (next === "mio-tts") {
      model = mioModels.find((m) => m.default)?.id ?? mioModels[0]?.id ?? "";
    }
  }

  async function onUploadRef(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    if (!file) return;
    try {
      const uploaded = await api.uploadReference(file);
      references = [uploaded, ...references];
      selectedRefId = String(uploaded.id);
      sourceKind = "upload";
    } catch (err) {
      error =
        err instanceof ApiError
          ? err.message
          : "音声ファイルをアップロードできませんでした。";
    } finally {
      input.value = "";
    }
  }

  async function registerVoice(event: Event) {
    event.preventDefault();
    error = "";
    notice = "";
    busy = true;
    try {
      const body: Record<string, unknown> = {
        name,
        engine: engineTab,
        model,
      };
      if (engineTab === "irodori") {
        body.caption = caption;
        if (sourceKind === "generation" && selectedGenId) {
          body.generation_id = Number(selectedGenId);
        } else if (selectedRefId) {
          body.reference_id = Number(selectedRefId);
        }
      } else if (mioMode === "preset") {
        body.preset_id = presetId;
      } else {
        if (sourceKind === "generation" && selectedGenId) {
          body.generation_id = Number(selectedGenId);
        } else if (selectedRefId) {
          body.reference_id = Number(selectedRefId);
        }
      }
      await api.addVoice(body);
      name = "";
      caption = "";
      notice = "話者を登録しました。";
      await loadVoices();
    } catch (err) {
      error =
        err instanceof ApiError ? err.message : "話者を登録できませんでした。";
    } finally {
      busy = false;
    }
  }

  async function registerPresetFromSelected() {
    if (!newPresetId.trim()) return;
    error = "";
    notice = "";
    try {
      const body =
        sourceKind === "generation" && selectedGenId
          ? {
              preset_id: newPresetId.trim(),
              generation_id: Number(selectedGenId),
            }
          : {
              preset_id: newPresetId.trim(),
              reference_id: Number(selectedRefId),
            };
      await api.saveMioPresetFromAudio(body);
      newPresetId = "";
      notice = "MioTTS プリセットを登録しました。";
      await loadPresets();
    } catch (err) {
      error =
        err instanceof ApiError
          ? err.message
          : "プリセットを登録できませんでした。";
    }
  }

  async function removePreset(id: string) {
    try {
      await api.deleteMioPreset(id);
      await loadPresets();
    } catch (err) {
      error =
        err instanceof ApiError
          ? err.message
          : "プリセットを削除できませんでした。";
    }
  }

  async function removeVoice(voice: Voice) {
    await api.deleteVoice(voice.id);
    await loadVoices();
  }

  function playOrStop(key: string, url: string) {
    if (playingKey === key) {
      stopAudio();
      return;
    }
    stopAudio();
    const el = new Audio(url);
    el.volume = playback.volume;
    el.onended = () => {
      if (playingKey === key) playingKey = null;
    };
    audioEl = el;
    playingKey = key;
    void el.play();
  }

  function stopAudio() {
    if (audioEl) {
      audioEl.pause();
      audioEl = null;
    }
    playingKey = null;
  }
</script>

<div class="voices-layout">
  <section class="card" aria-label="新しい話者を登録">
    <div class="tabs" role="tablist" aria-label="エンジン選択">
      <button
        type="button"
        role="tab"
        class:active={engineTab === "irodori"}
        aria-selected={engineTab === "irodori"}
        onclick={() => switchEngine("irodori")}
      >
        Irodori-TTS
      </button>
      <button
        type="button"
        role="tab"
        class:active={engineTab === "mio-tts"}
        aria-selected={engineTab === "mio-tts"}
        onclick={() => switchEngine("mio-tts")}
      >
        MioTTS
      </button>
    </div>

    <form class="voice-form" onsubmit={registerVoice}>
      <label class="field">
        <span>話者名</span>
        <input
          type="text"
          bind:value={name}
          required
          placeholder="例: 落ち着いた案内役"
        />
      </label>

      <label class="field">
        <span>モデル</span>
        <select bind:value={model}>
          {#if engineTab === "irodori"}
            {#each irodoriModels as m}
              <option value={m.id}>{m.label}</option>
            {/each}
          {:else}
            <option value="">MioTTS 既定モデル</option>
            {#each mioModels as m}
              <option value={m.id}>{m.label}</option>
            {/each}
          {/if}
        </select>
      </label>

      {#if engineTab === "mio-tts"}
        <div class="mode-row">
          <label>
            <input type="radio" bind:group={mioMode} value="reference" />
            <span>参照音声（ゼロショット・Irodori流用可）</span>
          </label>
          <label>
            <input type="radio" bind:group={mioMode} value="preset" />
            <span>MioTTS プリセット</span>
          </label>
        </div>
      {/if}

      {#if engineTab === "irodori" || mioMode === "reference"}
        <div class="source-box">
          <div class="mode-row">
            <label>
              <input type="radio" bind:group={sourceKind} value="generation" />
              <span>生成履歴から選ぶ（Irodori音声の流用も可）</span>
            </label>
            <label>
              <input type="radio" bind:group={sourceKind} value="upload" />
              <span>アップロード音声</span>
            </label>
          </div>

          {#if sourceKind === "generation"}
            <select bind:value={selectedGenId} aria-label="生成履歴の音声">
              {#each generations.slice(0, 40) as g}
                <option value={String(g.id)}>
                  #{g.id} [{g.engine ?? "irodori"}] {g.text.slice(0, 32)}
                </option>
              {/each}
            </select>
          {:else}
            <div class="ref-row">
              <select bind:value={selectedRefId} aria-label="参照音声">
                {#each references as r}
                  <option value={String(r.id)}>{r.name}</option>
                {/each}
              </select>
              <label class="upload-btn">
                音声を追加
                <input
                  type="file"
                  accept="audio/*"
                  onchange={onUploadRef}
                  hidden
                />
              </label>
            </div>
          {/if}
        </div>
      {:else}
        <label class="field">
          <span>プリセット</span>
          <select bind:value={presetId}>
            {#each mioPresets as p}
              <option value={p}>{p}</option>
            {/each}
          </select>
        </label>
      {/if}

      {#if engineTab === "irodori"}
        <label class="field">
          <span>話し方（任意）</span>
          <input
            type="text"
            bind:value={caption}
            placeholder="例: 穏やかで明瞭な語り口"
          />
        </label>
      {/if}

      {#if error}
        <p class="alert" role="alert">{error}</p>
      {/if}
      {#if notice}
        <p class="notice" role="status">{notice}</p>
      {/if}

      <button type="submit" class="primary" disabled={busy || !name.trim()}>
        話者を登録
      </button>
    </form>

    {#if engineTab === "mio-tts"}
      <details class="preset-mgr">
        <summary>MioTTS サーバー側プリセット管理 ({mioPresets.length})</summary>
        <div class="preset-add">
          <input
            type="text"
            bind:value={newPresetId}
            placeholder="新規プリセットID (英数字・_-)"
          />
          <button
            type="button"
            disabled={!newPresetId.trim()}
            onclick={registerPresetFromSelected}
          >
            選択中の音声から登録
          </button>
        </div>
        {#if mioCustomPresets.length > 0}
          <ul class="preset-list">
            {#each mioCustomPresets as p}
              <li>
                <span>{p}</span>
                <button
                  type="button"
                  class="icon-btn"
                  aria-label={`${p} を削除`}
                  onclick={() => removePreset(p)}
                >
                  <Icon name="trash" size={14} />
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </details>
    {/if}
  </section>

  <section class="list-col" aria-label="登録済みの話者">
    <h2>
      登録済みの話者 <span class="muted tabular"
        >({voicesState.items.length})</span
      >
    </h2>
    {#if voicesState.items.length === 0}
      <p class="card muted">まだ話者は登録されていません。</p>
    {:else}
      <div class="voice-list">
        {#each voicesState.items as v (v.id)}
          <article class="voice-card card">
            {#if v.audio_url}
              <button
                type="button"
                class="icon-btn"
                aria-label={playingKey === `v-${v.id}` ? "停止" : "試聴"}
                onclick={() => playOrStop(`v-${v.id}`, v.audio_url)}
              >
                <Icon
                  name={playingKey === `v-${v.id}` ? "stop" : "play"}
                  size={16}
                />
              </button>
            {/if}
            <div class="voice-meta">
              <div class="voice-head">
                <strong>{v.name}</strong>
                <span class="pill accent">{v.engine}</span>
                {#if v.preset_id}
                  <span class="pill">preset: {v.preset_id}</span>
                {/if}
              </div>
              <span class="muted voice-sub">{v.model || "既定モデル"}</span>
            </div>
            <button
              type="button"
              class="icon-btn"
              aria-label={`${v.name} を削除`}
              onclick={() => removeVoice(v)}
            >
              <Icon name="trash" size={15} />
            </button>
          </article>
        {/each}
      </div>
    {/if}
  </section>
</div>

<style lang="sass">
  .voices-layout
    display: grid
    grid-template-columns: 400px minmax(0, 1fr)
    gap: var(--sp-4)
    align-items: start

  .tabs
    display: flex
    gap: 6px
    margin-bottom: var(--sp-3)

  .tabs button.active
    background: var(--c-accent-subtle)
    border-color: var(--c-accent)
    color: var(--c-accent-ink)
    font-weight: 600

  .voice-form
    display: flex
    flex-direction: column
    gap: var(--sp-3)

  .field
    display: flex
    flex-direction: column
    gap: 4px
    font-size: var(--fs-sm)

  .mode-row
    display: flex
    flex-direction: column
    gap: 6px
    font-size: var(--fs-sm)

  .mode-row label
    display: flex
    align-items: center
    gap: 6px

  .source-box
    display: flex
    flex-direction: column
    gap: var(--sp-2)

  .ref-row
    display: flex
    gap: 6px

  .upload-btn
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    padding: 6px 10px
    font-size: var(--fs-sm)
    cursor: pointer
    white-space: nowrap

  .notice
    margin: 0
    font-size: var(--fs-sm)
    color: var(--c-accent-ink)

  .preset-mgr
    margin-top: var(--sp-4)
    border-top: 1px solid var(--c-border-subtle)
    padding-top: var(--sp-3)

  .preset-mgr summary
    font-size: var(--fs-sm)
    color: var(--c-muted)
    cursor: pointer

  .preset-add
    display: flex
    gap: 6px
    margin-top: var(--sp-2)

  .preset-list
    list-style: none
    padding: 0
    margin: var(--sp-2) 0 0
    display: flex
    flex-direction: column
    gap: 4px

  .preset-list li
    display: flex
    align-items: center
    justify-content: space-between
    padding: 4px 8px
    background: var(--c-wash-base)
    border-radius: var(--radius-sm)

  .list-col h2
    margin: 0 0 var(--sp-3)
    font-size: var(--fs-md)

  .voice-list
    display: flex
    flex-direction: column
    gap: var(--sp-2)

  .voice-card
    display: flex
    align-items: center
    gap: var(--sp-3)
    padding: var(--sp-3)

  .voice-meta
    min-width: 0
    flex: 1
    display: flex
    flex-direction: column
    gap: 2px

  .voice-head
    display: flex
    align-items: center
    gap: 6px
    flex-wrap: wrap

  .voice-sub
    font-size: var(--fs-xs)
    overflow: hidden
    text-overflow: ellipsis
    white-space: nowrap

  @media (max-width: 1023px)
    .voices-layout
      grid-template-columns: minmax(0, 1fr)
</style>
