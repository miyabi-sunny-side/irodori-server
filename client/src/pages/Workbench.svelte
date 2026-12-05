<script lang="ts">
  import { onMount } from "svelte";
  import {
    api,
    ApiError,
    type JobRecord,
    type ReferenceAudio,
    type TakeTargetInput,
  } from "../lib/api";
  import Icon from "../lib/Icon.svelte";
  import {
    info,
    labelsState,
    loadHold,
    loadInfo,
    loadLabels,
    loadVoices,
    playback,
    voicesState,
  } from "../lib/state.svelte";

  let formOpen = $state(true);
  let jobs = $state<JobRecord[]>([]);
  let references = $state<ReferenceAudio[]>([]);
  let loading = $state(true);
  let error = $state("");
  let submitting = $state(false);

  // Generation form state
  let text = $state("");
  let voiceId = $state<string>("");
  let selectedTargets = $state<string[]>([]);
  let mode = $state("design");
  let caption = $state("");
  let presetId = $state("jp_female");
  let referenceId = $state<string>("");
  let count = $state(1);
  let speed = $state(1.0);
  let silence = $state(0.0);
  let seed = $state("");
  let dictionaryEnabled = $state(true);
  let temperature = $state("0.8");
  let topP = $state("0.95");

  // Single-slot audio player
  let playingTakeId = $state<string | null>(null);
  let audioEl = $state<HTMLAudioElement | null>(null);

  let engines = $derived(info.value?.engines ?? []);
  let allModels = $derived(
    engines.flatMap((eng) =>
      eng.models.map((m) => ({
        key: `${eng.id}::${m.id}`,
        engine: eng.id,
        engineLabel: eng.label,
        available: eng.available,
        id: m.id,
        label: m.label,
      })),
    ),
  );
  let mioPresets = $derived(
    engines.find((e) => e.id === "mio-tts")?.presets ?? [],
  );
  let hasIrodoriTarget = $derived(
    selectedTargets.some((k) => k.startsWith("irodori::")),
  );
  let hasMioTarget = $derived(
    selectedTargets.some((k) => k.startsWith("mio-tts::")),
  );

  $effect(() => {
    if (selectedTargets.length === 0 && allModels.length > 0) {
      const firstAvail = allModels.find((m) => m.available) ?? allModels[0];
      selectedTargets = [firstAvail.key];
    }
  });

  $effect(() => {
    const activeLabel = labelsState.activeId;
    void refreshJobs(activeLabel);
  });

  onMount(() => {
    void loadInfo();
    void loadVoices();
    void loadReferences();
    const timer = window.setInterval(() => {
      if (
        jobs.some((j) =>
          j.takes.some((t) => t.status === "queued" || t.status === "running"),
        )
      ) {
        void refreshJobs(labelsState.activeId, true);
        void loadHold();
      }
    }, 1500);
    return () => {
      window.clearInterval(timer);
      stopAudio();
    };
  });

  async function loadReferences() {
    try {
      const res = await api.references();
      references = res.references ?? [];
    } catch {
      // Optional asset list.
    }
  }

  async function refreshJobs(labelId: string, silent = false) {
    if (!silent) loading = true;
    try {
      const res = await api.jobs(labelId);
      jobs = res.jobs ?? [];
    } catch (err) {
      if (!silent) {
        error =
          err instanceof ApiError
            ? err.message
            : "ジョブ一覧を読み込めませんでした。";
      }
    } finally {
      if (!silent) loading = false;
    }
  }

  function toggleTarget(key: string) {
    if (selectedTargets.includes(key)) {
      if (selectedTargets.length > 1) {
        selectedTargets = selectedTargets.filter((k) => k !== key);
      }
    } else {
      selectedTargets = [...selectedTargets, key];
    }
  }

  async function onUploadRef(event: Event) {
    const input = event.currentTarget as HTMLInputElement;
    const file = input.files?.[0];
    if (!file) return;
    try {
      const uploaded = await api.uploadReference(file);
      references = [uploaded, ...references];
      referenceId = String(uploaded.id);
    } catch (err) {
      error =
        err instanceof ApiError
          ? err.message
          : "参照音声をアップロードできませんでした。";
    } finally {
      input.value = "";
    }
  }

  async function submitJob(event: Event) {
    event.preventDefault();
    if (!text.trim()) return;
    error = "";
    submitting = true;
    try {
      const targets: TakeTargetInput[] = selectedTargets.map((key) => {
        const [engine, model] = key.split("::");
        const target: TakeTargetInput = { engine, model, count };
        if (seed.trim()) target.seed = seed.trim();
        if (engine === "mio-tts") {
          if (!voiceId && !referenceId && presetId) {
            target.preset_id = presetId;
          }
          const tVal = Number(temperature);
          const pVal = Number(topP);
          target.llm = {
            temperature: Number.isFinite(tVal) ? tVal : undefined,
            top_p: Number.isFinite(pVal) ? pVal : undefined,
          };
        }
        return target;
      });
      await api.createJob({
        label_id: labelsState.activeId,
        text,
        voice_id: voiceId ? Number(voiceId) : null,
        mode,
        caption,
        reference_ids: referenceId ? [Number(referenceId)] : [],
        dictionary_enabled: dictionaryEnabled,
        speed,
        silence,
        targets,
      });
      await Promise.all([
        refreshJobs(labelsState.activeId),
        loadLabels(),
        loadHold(),
      ]);
    } catch (err) {
      error =
        err instanceof ApiError
          ? err.message
          : "ジョブを投入できませんでした。";
    } finally {
      submitting = false;
    }
  }

  function playOrStop(takeId: string, url: string) {
    if (playingTakeId === takeId) {
      stopAudio();
      return;
    }
    stopAudio();
    const el = new Audio(url);
    el.volume = playback.volume;
    el.onended = () => {
      if (playingTakeId === takeId) playingTakeId = null;
    };
    audioEl = el;
    playingTakeId = takeId;
    void el.play();
  }

  function stopAudio() {
    if (audioEl) {
      audioEl.pause();
      audioEl = null;
    }
    playingTakeId = null;
  }

  async function addMoreTakes(jobId: string, extraCount: number) {
    try {
      await api.addTakes(jobId, { count: extraCount });
      await refreshJobs(labelsState.activeId, true);
      await loadHold();
    } catch (err) {
      error =
        err instanceof ApiError
          ? err.message
          : "テイクを追加できませんでした。";
    }
  }

  async function toggleAdopt(job: JobRecord, takeId: string) {
    const next = job.adopted_take_id === takeId ? null : takeId;
    try {
      await api.adoptTake(job.id, next);
      await refreshJobs(labelsState.activeId, true);
    } catch (err) {
      error =
        err instanceof ApiError ? err.message : "採用を更新できませんでした。";
    }
  }

  async function settle(jobId: string) {
    try {
      await api.settleJob(jobId);
      await refreshJobs(labelsState.activeId, true);
    } catch (err) {
      error =
        err instanceof ApiError
          ? err.message
          : "本採用を完了できませんでした。";
    }
  }

  async function toggleFav(takeId: string, current: boolean) {
    await api.setTakeFavorite(takeId, !current);
    await refreshJobs(labelsState.activeId, true);
  }

  async function cancelOrRetake(takeId: string, status: string) {
    if (status === "queued" || status === "running") {
      await api.cancelTake(takeId);
    } else {
      await api.retake(takeId);
    }
    await refreshJobs(labelsState.activeId, true);
    await loadHold();
  }

  async function removeTake(takeId: string) {
    await api.deleteTake(takeId);
    await refreshJobs(labelsState.activeId, true);
  }

  async function removeJob(jobId: string) {
    await api.deleteJob(jobId);
    await Promise.all([refreshJobs(labelsState.activeId, true), loadLabels()]);
  }

  function statusLabel(status: string): string {
    switch (status) {
      case "queued":
        return "待機中";
      case "running":
        return "生成中";
      case "done":
        return "完了";
      case "failed":
        return "失敗";
      case "canceled":
        return "中止";
      default:
        return status;
    }
  }
</script>

<div class="workbench" class:collapsed={!formOpen}>
  {#if formOpen}
    <section class="form-pane card" aria-label="音声生成フォーム">
      <div class="pane-head">
        <h2>生成設定</h2>
        <button
          type="button"
          class="icon-btn"
          title="フォームを折りたたむ"
          aria-label="フォームを折りたたむ"
          onclick={() => (formOpen = false)}
        >
          <Icon name="panel" size={16} />
        </button>
      </div>

      <form class="gen-form" onsubmit={submitJob}>
        <label class="field">
          <span>読み上げる文章</span>
          <textarea
            rows="4"
            bind:value={text}
            required
            placeholder="セリフを入力..."></textarea>
        </label>

        <label class="field">
          <span>話者（任意）</span>
          <select bind:value={voiceId}>
            <option value="">話者を使わずモデル直接指定</option>
            {#each voicesState.items as v}
              <option value={String(v.id)}>
                {v.name} ({v.engine})
              </option>
            {/each}
          </select>
        </label>

        <fieldset class="model-picker">
          <legend>エンジン・モデル（複数選択で横断比較）</legend>
          <div class="model-list">
            {#each allModels as m}
              <label class="model-opt" class:unavailable={!m.available}>
                <input
                  type="checkbox"
                  checked={selectedTargets.includes(m.key)}
                  onchange={() => toggleTarget(m.key)}
                />
                <span class="model-eng">{m.engineLabel}</span>
                <span class="model-name">{m.label}</span>
              </label>
            {/each}
          </div>
        </fieldset>

        {#if !voiceId && hasIrodoriTarget}
          <label class="field">
            <span>Irodori モード</span>
            <select bind:value={mode}>
              <option value="design">言葉で声を作る（ボイスデザイン）</option>
              <option value="clone">お手本の声に似せる（クローン）</option>
              <option value="both">お手本の声＋話し方を指定</option>
              <option value="auto">文章だけでおまかせ</option>
            </select>
          </label>
          {#if mode === "design" || mode === "both"}
            <label class="field">
              <span>話し方（キャプション）</span>
              <input
                type="text"
                bind:value={caption}
                placeholder="例: 明るく落ち着いた若い女性の声"
              />
            </label>
          {/if}
        {/if}

        {#if !voiceId && hasMioTarget}
          <label class="field">
            <span>MioTTS プリセット（参照音声なしの場合）</span>
            <select bind:value={presetId}>
              {#each mioPresets as p}
                <option value={p}>{p}</option>
              {/each}
              {#if mioPresets.length === 0}
                <option value="jp_female">jp_female</option>
              {/if}
            </select>
          </label>
        {/if}

        {#if !voiceId && (hasMioTarget || mode === "clone" || mode === "both")}
          <div class="field">
            <span>参照音声（任意・ゼロショット複製）</span>
            <div class="ref-row">
              <select bind:value={referenceId} aria-label="参照音声の選択">
                <option value="">なし</option>
                {#each references as r}
                  <option value={String(r.id)}>{r.name}</option>
                {/each}
              </select>
              <label class="upload-btn">
                追加
                <input
                  type="file"
                  accept="audio/*"
                  onchange={onUploadRef}
                  hidden
                />
              </label>
            </div>
          </div>
        {/if}

        <div class="count-row">
          <span class="field-label">モデルごとのテイク数</span>
          <div class="seg">
            {#each [1, 3, 5] as n}
              <button
                type="button"
                class:active={count === n}
                onclick={() => (count = n)}
              >
                <span class="tabular">{n}</span>
              </button>
            {/each}
          </div>
        </div>

        <details class="adv">
          <summary>詳細パラメータ（話速・無音・シード・LLM）</summary>
          <div class="adv-grid">
            <label class="field">
              <span
                >話速 (<span class="tabular">{speed.toFixed(2)}</span>x)</span
              >
              <input
                type="number"
                min="0.5"
                max="2"
                step="0.05"
                bind:value={speed}
              />
            </label>
            <label class="field">
              <span
                >末尾無音 (<span class="tabular">{silence.toFixed(1)}</span
                >s)</span
              >
              <input
                type="number"
                min="0"
                max="10"
                step="0.1"
                bind:value={silence}
              />
            </label>
            <label class="field">
              <span>シード（任意）</span>
              <input type="text" bind:value={seed} placeholder="自動" />
            </label>
            {#if hasMioTarget}
              <label class="field">
                <span>Temperature</span>
                <input type="text" bind:value={temperature} />
              </label>
              <label class="field">
                <span>Top-p</span>
                <input type="text" bind:value={topP} />
              </label>
            {/if}
            <label class="check-row">
              <input type="checkbox" bind:checked={dictionaryEnabled} />
              <span>読み辞書を適用</span>
            </label>
          </div>
        </details>

        {#if error}
          <p class="alert" role="alert">{error}</p>
        {/if}

        <button
          type="submit"
          class="primary submit-btn"
          disabled={submitting || !text.trim()}
        >
          {submitting ? "投入中..." : "生成をキューに追加"}
        </button>
      </form>
    </section>
  {/if}

  <section class="jobs-pane" aria-label="ジョブとマルチテイク比較">
    <div class="jobs-head">
      {#if !formOpen}
        <button type="button" onclick={() => (formOpen = true)}>
          <Icon name="panel" size={16} />
          <span>生成フォーム</span>
        </button>
      {/if}
      <h2 class="pane-title">
        試聴・比較 <span class="muted tabular">({jobs.length})</span>
      </h2>
      <div class="spacer"></div>
      <button
        type="button"
        class="quiet"
        onclick={() => refreshJobs(labelsState.activeId)}
      >
        <Icon name="refresh" size={15} />
        <span>更新</span>
      </button>
    </div>

    {#if loading && jobs.length === 0}
      <p class="empty muted">読み込み中...</p>
    {:else if jobs.length === 0}
      <div class="empty card">
        <p>このラベルにはまだジョブがありません。</p>
        <p class="muted">
          左のフォームでセリフとモデルを選んで生成を投入してください。
        </p>
      </div>
    {:else}
      <div class="job-list">
        {#each jobs as job (job.id)}
          <article class="job-card card">
            <header class="job-head">
              <div class="job-meta">
                <p class="job-text">{job.text}</p>
                <div class="job-tags">
                  {#if job.character}
                    <span class="pill">{job.character}</span>
                  {/if}
                  <span class="pill tabular">{job.takes.length} テイク</span>
                  {#if job.adopted_take_id}
                    <span class="pill accent">採用あり</span>
                  {/if}
                </div>
              </div>
              <div class="job-ops">
                <button
                  type="button"
                  class="quiet btn-xs"
                  onclick={() => addMoreTakes(job.id, 1)}
                >
                  +1
                </button>
                <button
                  type="button"
                  class="quiet btn-xs"
                  onclick={() => addMoreTakes(job.id, 3)}
                >
                  +3
                </button>
                {#if job.adopted_take_id && job.takes.length > 1}
                  <button
                    type="button"
                    class="btn-xs"
                    onclick={() => settle(job.id)}
                  >
                    本採用
                  </button>
                {/if}
                <button
                  type="button"
                  class="icon-btn"
                  title="ジョブを削除"
                  aria-label="ジョブを削除"
                  onclick={() => removeJob(job.id)}
                >
                  <Icon name="trash" size={15} />
                </button>
              </div>
            </header>

            <div class="take-grid">
              {#each job.takes as take, idx (take.id)}
                <div
                  class="take-row"
                  class:adopted={job.adopted_take_id === take.id}
                >
                  <span class="take-idx tabular">#{idx + 1}</span>
                  {#if take.status === "done" && take.audio_url}
                    <button
                      type="button"
                      class="icon-btn play-slot"
                      aria-label={playingTakeId === take.id ? "停止" : "再生"}
                      onclick={() => playOrStop(take.id, take.audio_url!)}
                    >
                      <Icon
                        name={playingTakeId === take.id ? "stop" : "play"}
                        size={16}
                      />
                    </button>
                  {:else}
                    <span class="pill" class:danger={take.status === "failed"}>
                      {statusLabel(take.status)}
                    </span>
                  {/if}

                  <div class="take-info">
                    <span class="take-model">
                      {take.engine} / {take.model || "既定"}
                    </span>
                    {#if take.seed}
                      <span class="muted tabular take-seed"
                        >seed {take.seed}</span
                      >
                    {/if}
                    {#if take.error}
                      <span class="take-err">{take.error}</span>
                    {/if}
                  </div>

                  <div class="take-ops">
                    {#if take.status === "done"}
                      <button
                        type="button"
                        class="btn-xs"
                        class:accent-btn={job.adopted_take_id === take.id}
                        onclick={() => toggleAdopt(job, take.id)}
                      >
                        <Icon name="check" size={14} />
                        <span
                          >{job.adopted_take_id === take.id
                            ? "採用中"
                            : "採用"}</span
                        >
                      </button>
                      <button
                        type="button"
                        class="icon-btn"
                        class:fav-on={take.favorite}
                        aria-label="お気に入り"
                        onclick={() => toggleFav(take.id, take.favorite)}
                      >
                        <Icon name="star" size={15} />
                      </button>
                    {:else}
                      <button
                        type="button"
                        class="quiet btn-xs"
                        onclick={() => cancelOrRetake(take.id, take.status)}
                      >
                        {take.status === "queued" || take.status === "running"
                          ? "中止"
                          : "再生成"}
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="icon-btn"
                      aria-label="テイクを削除"
                      onclick={() => removeTake(take.id)}
                    >
                      <Icon name="trash" size={14} />
                    </button>
                  </div>
                </div>
              {/each}
            </div>
          </article>
        {/each}
      </div>
    {/if}
  </section>
</div>

<style lang="sass">
  .workbench
    display: grid
    grid-template-columns: 360px minmax(0, 1fr)
    gap: var(--sp-4)
    align-items: start

  .workbench.collapsed
    grid-template-columns: minmax(0, 1fr)

  .pane-head, .jobs-head
    display: flex
    align-items: center
    gap: var(--sp-2)
    margin-bottom: var(--sp-3)

  .pane-head h2, .pane-title
    margin: 0
    font-size: var(--fs-md)
    font-weight: 600

  .pane-head h2
    flex: 1

  .spacer
    flex: 1

  .gen-form
    display: flex
    flex-direction: column
    gap: var(--sp-3)

  .field
    display: flex
    flex-direction: column
    gap: 4px
    font-size: var(--fs-sm)

  .field-label
    font-size: var(--fs-sm)

  .model-picker
    border: 1px solid var(--c-border-subtle)
    border-radius: var(--radius-sm)
    padding: var(--sp-2) var(--sp-3)
    margin: 0

  .model-picker legend
    font-size: var(--fs-xs)
    color: var(--c-muted)
    padding: 0 4px

  .model-list
    display: flex
    flex-direction: column
    gap: 6px
    max-height: 180px
    overflow-y: auto

  .model-opt
    display: flex
    align-items: center
    gap: 8px
    font-size: var(--fs-sm)
    cursor: pointer

  .model-opt.unavailable
    opacity: 0.5

  .model-eng
    font-size: var(--fs-xs)
    color: var(--c-accent-ink)
    min-width: 64px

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

  .count-row
    display: flex
    align-items: center
    justify-content: space-between

  .seg
    display: inline-flex
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    overflow: hidden

  .seg button
    border: 0
    border-radius: 0
    min-height: 30px
    padding: 4px 12px

  .seg button.active
    background: var(--c-accent-subtle)
    color: var(--c-accent-ink)
    font-weight: 600

  .adv
    border-top: 1px solid var(--c-border-subtle)
    padding-top: var(--sp-2)

  .adv summary
    font-size: var(--fs-sm)
    color: var(--c-muted)
    cursor: pointer

  .adv-grid
    display: grid
    grid-template-columns: 1fr 1fr
    gap: var(--sp-2)
    margin-top: var(--sp-2)

  .check-row
    grid-column: 1 / -1
    display: flex
    align-items: center
    gap: 8px
    font-size: var(--fs-sm)

  .submit-btn
    width: 100%

  .job-list
    display: flex
    flex-direction: column
    gap: var(--sp-3)

  .job-card
    display: flex
    flex-direction: column
    gap: var(--sp-3)

  .job-head
    display: flex
    align-items: flex-start
    justify-content: space-between
    gap: var(--sp-3)

  .job-meta
    min-width: 0
    flex: 1

  .job-text
    margin: 0 0 6px
    font-weight: 500
    word-break: break-word

  .job-tags
    display: flex
    flex-wrap: wrap
    gap: 6px

  .job-ops
    display: flex
    align-items: center
    gap: 4px
    flex-shrink: 0

  .btn-xs
    min-height: 28px
    padding: 2px 8px
    font-size: var(--fs-xs)

  .take-grid
    display: flex
    flex-direction: column
    gap: 6px

  .take-row
    display: flex
    align-items: center
    gap: 8px
    padding: 6px 8px
    border: 1px solid var(--c-border-subtle)
    border-radius: var(--radius-sm)
    background: var(--c-wash-base)

  .take-row.adopted
    border-color: var(--c-accent)
    background: var(--c-accent-subtle)

  .take-idx
    font-size: var(--fs-xs)
    color: var(--c-muted)
    min-width: 24px

  .take-info
    min-width: 0
    flex: 1
    display: flex
    flex-wrap: wrap
    align-items: center
    gap: 8px

  .take-model
    font-size: var(--fs-sm)
    overflow: hidden
    text-overflow: ellipsis
    white-space: nowrap

  .take-seed
    font-size: var(--fs-xs)

  .take-err
    font-size: var(--fs-xs)
    color: var(--c-danger)

  .take-ops
    display: flex
    align-items: center
    gap: 4px
    flex-shrink: 0

  .accent-btn
    border-color: var(--c-accent)
    color: var(--c-accent-ink)

  .fav-on
    color: var(--c-accent)

  .empty
    text-align: center
    padding: var(--sp-5)

  @media (max-width: 1023px)
    .workbench
      grid-template-columns: minmax(0, 1fr)

    .take-row
      flex-wrap: wrap
</style>
