<script lang="ts">
  import { onMount } from "svelte";
  import {
    api,
    ApiError,
    type MultiScriptState,
    type ScriptCardDoc,
    type ScriptSummary,
  } from "../lib/api";
  import Icon from "../lib/Icon.svelte";
  import {
    info,
    labelsState,
    loadHold,
    loadInfo,
    loadVoices,
    playback,
    voicesState,
  } from "../lib/state.svelte";

  let listOpen = $state(true);
  let scripts = $state<ScriptSummary[]>([]);
  let active = $state<MultiScriptState | null>(null);
  let error = $state("");
  let saving = $state(false);
  let playingKey = $state<string | null>(null);
  let playlistPlaying = $state(false);
  let audioEl = $state<HTMLAudioElement | null>(null);

  let engines = $derived(info.value?.engines ?? []);

  $effect(() => {
    const labelId = labelsState.activeId;
    void loadScriptsForLabel(labelId);
  });

  onMount(() => {
    void loadInfo();
    void loadVoices();
    const timer = window.setInterval(() => {
      if (
        active &&
        active.cards.some(
          (c) => c.status === "queued" || c.status === "running",
        )
      ) {
        void reloadActive(true);
        void loadHold();
      }
    }, 1500);
    return () => {
      window.clearInterval(timer);
      stopAudio();
    };
  });

  async function loadScriptsForLabel(labelId: string) {
    error = "";
    try {
      const res = await api.scripts(labelId);
      scripts = res.scripts ?? [];
      if (scripts.length > 0) {
        await openScript(scripts[0].id);
      } else {
        active = null;
      }
    } catch (err) {
      error =
        err instanceof ApiError
          ? err.message
          : "台本一覧を読み込めませんでした。";
    }
  }

  async function openScript(id: string) {
    try {
      active = await api.getScriptById(id);
    } catch (err) {
      error =
        err instanceof ApiError ? err.message : "台本を開けませんでした。";
    }
  }

  async function reloadActive(silent = false) {
    if (!active) return;
    try {
      active = await api.getScriptById(active.id);
    } catch (err) {
      if (!silent) {
        error =
          err instanceof ApiError
            ? err.message
            : "台本を読み直せませんでした。";
      }
    }
  }

  async function createNewScript(copyFrom?: string) {
    error = "";
    try {
      const created = await api.createScript({
        label_id: labelsState.activeId,
        title: copyFrom ? undefined : `台本 ${scripts.length + 1}`,
        copy_from: copyFrom,
      });
      await loadScriptsForLabel(labelsState.activeId);
      active = created;
    } catch (err) {
      error =
        err instanceof ApiError ? err.message : "台本を作成できませんでした。";
    }
  }

  async function removeScript(id: string) {
    try {
      await api.deleteScriptById(id);
      await loadScriptsForLabel(labelsState.activeId);
    } catch (err) {
      error =
        err instanceof ApiError ? err.message : "台本を削除できませんでした。";
    }
  }

  async function saveActive() {
    if (!active) return;
    saving = true;
    error = "";
    try {
      active = await api.putScriptById(active.id, {
        revision: active.revision,
        title: active.title,
        script: active.script,
      });
      const list = await api.scripts(labelsState.activeId);
      scripts = list.scripts ?? [];
    } catch (err) {
      error =
        err instanceof ApiError ? err.message : "台本を保存できませんでした。";
    } finally {
      saving = false;
    }
  }

  function addCard() {
    if (!active) return;
    const prev = active.script.cards[active.script.cards.length - 1];
    const next: ScriptCardDoc = {
      id: crypto.randomUUID().replace(/-/g, ""),
      text: "",
      voice_id: prev?.voice_id ?? null,
      speed: prev?.speed ?? 1.0,
      silence: prev?.silence ?? 0.0,
      engine: prev?.engine,
      model: prev?.model,
      preset_id: prev?.preset_id,
    };
    active.script.cards = [...active.script.cards, next];
    void saveActive();
  }

  function removeCard(cardId: string) {
    if (!active || active.script.cards.length <= 1) return;
    active.script.cards = active.script.cards.filter((c) => c.id !== cardId);
    void saveActive();
  }

  async function generateAll() {
    if (!active) return;
    await saveActive();
    if (!active) return;
    try {
      const res = await api.generateScriptCards(active.id);
      active = res.state;
      await loadHold();
    } catch (err) {
      error =
        err instanceof ApiError ? err.message : "生成を投入できませんでした。";
    }
  }

  async function addCardTake(cardId: string, count = 1) {
    if (!active) return;
    await saveActive();
    if (!active) return;
    try {
      await api.addCardTakes(active.id, cardId, { count });
      await reloadActive(true);
      await loadHold();
    } catch (err) {
      error =
        err instanceof ApiError
          ? err.message
          : "テイクを追加できませんでした。";
    }
  }

  async function adoptCard(cardId: string, takeId: string) {
    if (!active) return;
    await api.adoptCardTake(active.id, cardId, takeId);
    await reloadActive(true);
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

  async function togglePlaylist() {
    if (playlistPlaying) {
      stopAudio();
      return;
    }
    if (!active) return;
    try {
      const { tracks } = await api.scriptPlaylist(active.id);
      if (tracks.length === 0) return;
      playlistPlaying = true;
      let idx = 0;
      const playNext = () => {
        if (!playlistPlaying || idx >= tracks.length) {
          stopAudio();
          return;
        }
        const track = tracks[idx++];
        const el = new Audio(track.audio_url);
        el.volume = playback.volume;
        el.onended = playNext;
        audioEl = el;
        playingKey = track.take_id;
        void el.play();
      };
      playNext();
    } catch (err) {
      error =
        err instanceof ApiError ? err.message : "連続再生できませんでした。";
    }
  }

  function stopAudio() {
    if (audioEl) {
      audioEl.pause();
      audioEl = null;
    }
    playingKey = null;
    playlistPlaying = false;
  }

  function statusFor(cardId: string) {
    return active?.cards.find((c) => c.id === cardId);
  }
</script>

<div class="scripts-layout" class:collapsed={!listOpen}>
  {#if listOpen}
    <aside class="list-pane card" aria-label="台本一覧">
      <div class="pane-head">
        <h2>台本一覧</h2>
        <button
          type="button"
          class="icon-btn"
          title="新規台本"
          aria-label="新規台本を作成"
          onclick={() => createNewScript()}
        >
          <Icon name="plus" size={16} />
        </button>
        <button
          type="button"
          class="icon-btn"
          title="一覧を折りたたむ"
          aria-label="台本一覧を折りたたむ"
          onclick={() => (listOpen = false)}
        >
          <Icon name="panel" size={16} />
        </button>
      </div>

      {#if scripts.length === 0}
        <p class="muted empty-sm">このラベルに台本はありません。</p>
      {:else}
        <ul class="script-list">
          {#each scripts as s (s.id)}
            <li class:active={active?.id === s.id}>
              <button
                type="button"
                class="script-item"
                onclick={() => openScript(s.id)}
              >
                <span class="script-name">{s.title}</span>
                <span class="muted tabular">{s.card_count}枚</span>
              </button>
              <button
                type="button"
                class="icon-btn"
                title="複製"
                aria-label="台本を複製"
                onclick={() => createNewScript(s.id)}
              >
                <Icon name="copy" size={14} />
              </button>
              <button
                type="button"
                class="icon-btn"
                title="削除"
                aria-label="台本を削除"
                onclick={() => removeScript(s.id)}
              >
                <Icon name="trash" size={14} />
              </button>
            </li>
          {/each}
        </ul>
      {/if}
    </aside>
  {/if}

  <section class="editor-pane" aria-label="台本エディタ">
    {#if !active}
      <div class="empty card">
        {#if !listOpen}
          <button type="button" onclick={() => (listOpen = true)}>
            台本一覧を開く
          </button>
        {/if}
        <p>台本を選ぶか、新しく作成してください。</p>
        <button type="button" class="primary" onclick={() => createNewScript()}>
          新しい台本を作成
        </button>
      </div>
    {:else}
      <div class="toolbar">
        {#if !listOpen}
          <button
            type="button"
            class="icon-btn"
            aria-label="台本一覧を開く"
            onclick={() => (listOpen = true)}
          >
            <Icon name="panel" size={16} />
          </button>
        {/if}
        <input
          type="text"
          class="title-input"
          aria-label="台本タイトル"
          bind:value={active.title}
          onblur={saveActive}
        />
        <button type="button" onclick={togglePlaylist}>
          <Icon name={playlistPlaying ? "stop" : "play"} size={15} />
          <span>{playlistPlaying ? "停止" : "連続再生"}</span>
        </button>
        <a
          class="export-link"
          href={`/api/scripts/${encodeURIComponent(active.id)}/export?kind=wav`}
          download
        >
          WAV
        </a>
        <a
          class="export-link"
          href={`/api/scripts/${encodeURIComponent(active.id)}/export?kind=zip`}
          download
        >
          ZIP
        </a>
        <button type="button" class="primary" onclick={generateAll}>
          未生成を一括生成
        </button>
      </div>

      {#if error}
        <p class="alert" role="alert">{error}</p>
      {/if}

      <div class="cards">
        {#each active.script.cards as card, idx (card.id)}
          {@const st = statusFor(card.id)}
          <article class="script-card card">
            <div class="card-top">
              <span class="card-num tabular">#{idx + 1}</span>
              <select
                aria-label={`セリフ ${idx + 1} の話者`}
                value={card.voice_id === null ? "" : String(card.voice_id)}
                onchange={(e) => {
                  const val = (e.currentTarget as HTMLSelectElement).value;
                  card.voice_id = val ? Number(val) : null;
                  void saveActive();
                }}
              >
                <option value="">話者未指定</option>
                {#each voicesState.items as v}
                  <option value={String(v.id)}>{v.name} ({v.engine})</option>
                {/each}
              </select>

              <select
                aria-label={`セリフ ${idx + 1} のエンジン`}
                value={card.engine ?? ""}
                onchange={(e) => {
                  const val = (e.currentTarget as HTMLSelectElement).value;
                  card.engine = val || undefined;
                  void saveActive();
                }}
              >
                <option value="">話者の既定エンジン</option>
                {#each engines as eng}
                  <option value={eng.id}>{eng.label}</option>
                {/each}
              </select>

              <button
                type="button"
                class="quiet btn-xs"
                onclick={() => addCardTake(card.id, 1)}
              >
                +1テイク
              </button>
              <button
                type="button"
                class="icon-btn"
                aria-label="カードを削除"
                disabled={active.script.cards.length <= 1}
                onclick={() => removeCard(card.id)}
              >
                <Icon name="trash" size={14} />
              </button>
            </div>

            <textarea
              rows="2"
              aria-label={`セリフ ${idx + 1} の文章`}
              bind:value={card.text}
              onblur={saveActive}
              placeholder="セリフを入力..."></textarea>

            {#if st?.job && st.job.takes.length > 0}
              <div class="card-takes">
                {#each st.job.takes as take, tIdx (take.id)}
                  <div
                    class="mini-take"
                    class:adopted={st.adopted_take_id === take.id}
                  >
                    <span class="tabular">T{tIdx + 1}</span>
                    {#if take.status === "done" && take.audio_url}
                      <button
                        type="button"
                        class="icon-btn"
                        aria-label={playingKey === take.id ? "停止" : "再生"}
                        onclick={() => playOrStop(take.id, take.audio_url!)}
                      >
                        <Icon
                          name={playingKey === take.id ? "stop" : "play"}
                          size={14}
                        />
                      </button>
                      <button
                        type="button"
                        class="quiet btn-xs"
                        onclick={() => adoptCard(card.id, take.id)}
                      >
                        {st.adopted_take_id === take.id ? "採用中" : "採用"}
                      </button>
                    {:else}
                      <span class="pill">{take.status}</span>
                    {/if}
                    <span class="muted">{take.engine}</span>
                  </div>
                {/each}
              </div>
            {/if}
          </article>
        {/each}
      </div>

      <div class="editor-foot">
        <button type="button" onclick={addCard}>
          <Icon name="plus" size={15} />
          <span>セリフを追加</span>
        </button>
        {#if saving}
          <span class="muted">保存中...</span>
        {/if}
      </div>
    {/if}
  </section>
</div>

<style lang="sass">
  .scripts-layout
    display: grid
    grid-template-columns: 260px minmax(0, 1fr)
    gap: var(--sp-4)
    align-items: start

  .scripts-layout.collapsed
    grid-template-columns: minmax(0, 1fr)

  .pane-head
    display: flex
    align-items: center
    gap: 6px
    margin-bottom: var(--sp-3)

  .pane-head h2
    margin: 0
    font-size: var(--fs-md)
    flex: 1

  .script-list
    list-style: none
    margin: 0
    padding: 0
    display: flex
    flex-direction: column
    gap: 4px

  .script-list li
    display: flex
    align-items: center
    gap: 2px
    border-radius: var(--radius-sm)

  .script-list li.active
    background: var(--c-accent-subtle)

  .script-item
    flex: 1
    min-width: 0
    border: 0
    justify-content: space-between
    padding: 6px 8px

  .script-name
    overflow: hidden
    text-overflow: ellipsis
    white-space: nowrap

  .toolbar
    display: flex
    align-items: center
    gap: var(--sp-2)
    margin-bottom: var(--sp-3)
    flex-wrap: wrap

  .title-input
    flex: 1
    min-width: 160px
    font-weight: 600

  .export-link
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    padding: 6px 10px
    font-size: var(--fs-sm)
    color: var(--c-on-surface)

  .cards
    display: flex
    flex-direction: column
    gap: var(--sp-3)

  .script-card
    display: flex
    flex-direction: column
    gap: var(--sp-2)

  .card-top
    display: flex
    align-items: center
    gap: var(--sp-2)
    flex-wrap: wrap

  .card-top select
    width: auto
    flex: 1
    min-width: 130px

  .card-num
    font-size: var(--fs-xs)
    color: var(--c-muted)
    min-width: 26px

  .card-takes
    display: flex
    flex-wrap: wrap
    gap: 6px

  .mini-take
    display: inline-flex
    align-items: center
    gap: 6px
    padding: 3px 8px
    border: 1px solid var(--c-border-subtle)
    border-radius: var(--radius-sm)
    background: var(--c-wash-base)
    font-size: var(--fs-xs)

  .mini-take.adopted
    border-color: var(--c-accent)
    background: var(--c-accent-subtle)

  .btn-xs
    min-height: 26px
    padding: 2px 8px
    font-size: var(--fs-xs)

  .editor-foot
    margin-top: var(--sp-3)
    display: flex
    align-items: center
    gap: var(--sp-3)

  .empty, .empty-sm
    text-align: center
    padding: var(--sp-4)

  @media (max-width: 1023px)
    .scripts-layout
      grid-template-columns: minmax(0, 1fr)
</style>
