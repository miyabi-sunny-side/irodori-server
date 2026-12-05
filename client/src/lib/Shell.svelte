<script lang="ts">
  import type { Snippet } from "svelte";
  import { api, ApiError } from "./api";
  import Icon, { type IconName } from "./Icon.svelte";
  import Modal from "./Modal.svelte";
  import { navigate, router } from "./router.svelte";
  import { routes } from "./routes";
  import { holdState, labelsState, loadHold, loadLabels } from "./state.svelte";
  import ThemeModal from "./ThemeModal.svelte";

  let { children }: { children: Snippet } = $props();

  const NAV_GROUPS: {
    group: string;
    items: { index: number; href: string; label: string; icon: IconName }[];
  }[] = [
    {
      group: "制作",
      items: [
        { index: 0, href: "/", label: "試聴", icon: "wave" },
        { index: 1, href: "/scripts", label: "台本", icon: "script" },
      ],
    },
    {
      group: "資産",
      items: [
        { index: 2, href: "/voices", label: "話者", icon: "voices" },
        { index: 3, href: "/dictionary", label: "辞書", icon: "book" },
      ],
    },
    {
      group: "記録",
      items: [{ index: 4, href: "/history", label: "履歴", icon: "history" }],
    },
  ];

  let drawerOpen = $state(false);
  let themeOpen = $state(false);
  let shortcutsOpen = $state(false);
  let labelModalOpen = $state(false);
  let labelFormMode = $state<"create" | "rename">("create");
  let labelNameInput = $state("");
  let labelError = $state("");
  let labelBusy = $state(false);

  let currentTitle = $derived(routes[router.index]?.title ?? "試聴・比較");
  let showLabelTabs = $derived(
    router.index === 0 || router.index === 1 || router.index === 4,
  );
  let activeLabel = $derived(
    labelsState.items.find((l) => l.id === labelsState.activeId) ?? null,
  );

  function onkeydown(event: KeyboardEvent) {
    if (
      event.target instanceof HTMLInputElement ||
      event.target instanceof HTMLTextAreaElement ||
      event.target instanceof HTMLSelectElement
    ) {
      return;
    }
    if (event.key === "?" && !event.ctrlKey && !event.metaKey) {
      event.preventDefault();
      shortcutsOpen = !shortcutsOpen;
    } else if (event.key === "Escape") {
      drawerOpen = false;
      shortcutsOpen = false;
      labelModalOpen = false;
    }
  }

  function openCreateLabel() {
    labelFormMode = "create";
    labelNameInput = "";
    labelError = "";
    labelModalOpen = true;
  }

  function openRenameLabel() {
    if (!activeLabel) return;
    labelFormMode = "rename";
    labelNameInput = activeLabel.name;
    labelError = "";
    labelModalOpen = true;
  }

  async function submitLabel(event: Event) {
    event.preventDefault();
    labelError = "";
    labelBusy = true;
    try {
      if (labelFormMode === "create") {
        const created = await api.createLabel(labelNameInput);
        await loadLabels();
        labelsState.activeId = created.id;
      } else if (activeLabel) {
        await api.renameLabel(activeLabel.id, labelNameInput);
        await loadLabels();
      }
      labelModalOpen = false;
    } catch (error) {
      labelError =
        error instanceof ApiError
          ? error.message
          : "ラベルを保存できませんでした。";
    } finally {
      labelBusy = false;
    }
  }

  async function removeActiveLabel() {
    if (!activeLabel || activeLabel.id === "default") return;
    labelError = "";
    labelBusy = true;
    try {
      await api.deleteLabel(activeLabel.id);
      labelsState.activeId = "default";
      await loadLabels();
      labelModalOpen = false;
    } catch (error) {
      labelError =
        error instanceof ApiError
          ? error.message
          : "ラベルを削除できませんでした。";
    } finally {
      labelBusy = false;
    }
  }

  async function resumeHold() {
    try {
      await api.deleteHold();
      await loadHold();
    } catch {
      // Surface on Settings if owner-locked.
      navigate("/settings");
    }
  }
</script>

<svelte:window {onkeydown} />

<div class="shell">
  <!-- Wide left icon rail (>= 1024px) -->
  <aside class="rail" aria-label="メインナビゲーション">
    <a class="brand" href="/" title="voice-desk">
      <img src="/favicon.svg" alt="voice-desk" width="34" height="34" />
    </a>

    <nav class="rail-nav">
      {#each NAV_GROUPS as section, idx}
        {#if idx > 0}
          <hr class="rail-sep" />
        {/if}
        <div class="rail-group" role="group" aria-label={section.group}>
          {#each section.items as item}
            <a
              class="rail-item"
              class:active={router.index === item.index}
              href={item.href}
              aria-current={router.index === item.index ? "page" : undefined}
            >
              <Icon name={item.icon} size={20} />
              <span>{item.label}</span>
            </a>
          {/each}
        </div>
      {/each}
    </nav>

    <div class="rail-foot">
      <hr class="rail-sep" />
      <button
        type="button"
        class="rail-item"
        onclick={() => (themeOpen = true)}
        aria-label="テーマを切り替え"
      >
        <Icon name="theme" size={19} />
        <span>テーマ</span>
      </button>
      <a
        class="rail-item"
        class:active={router.index === 5}
        href="/settings"
        aria-current={router.index === 5 ? "page" : undefined}
      >
        <Icon name="settings" size={19} />
        <span>設定</span>
      </a>
    </div>
  </aside>

  <!-- Narrow mobile top bar (< 1024px) -->
  <header class="mobile-bar">
    <button
      type="button"
      class="icon-btn"
      aria-label="メニューを開く"
      aria-expanded={drawerOpen}
      onclick={() => (drawerOpen = true)}
    >
      <Icon name="menu" size={20} />
    </button>
    <a class="mobile-brand" href="/">
      <img src="/favicon.svg" alt="" width="24" height="24" />
      <span>voice-desk</span>
    </a>
    <span class="mobile-title">{currentTitle}</span>
  </header>

  {#if drawerOpen}
    <button
      type="button"
      class="drawer-backdrop"
      aria-label="メニューを閉じる"
      onclick={() => (drawerOpen = false)}
    ></button>
    <aside class="drawer" aria-label="モバイルメニュー">
      <div class="drawer-head">
        <span class="drawer-brand">voice-desk</span>
        <button
          type="button"
          class="icon-btn"
          aria-label="閉じる"
          onclick={() => (drawerOpen = false)}
        >
          <Icon name="close" size={18} />
        </button>
      </div>
      <nav class="drawer-nav">
        {#each NAV_GROUPS as section}
          <div class="drawer-section">{section.group}</div>
          {#each section.items as item}
            <a
              class="drawer-link"
              class:active={router.index === item.index}
              href={item.href}
              onclick={() => (drawerOpen = false)}
            >
              <Icon name={item.icon} size={18} />
              <span>{item.label}</span>
            </a>
          {/each}
        {/each}
        <hr class="rail-sep" />
        <button
          type="button"
          class="drawer-link"
          onclick={() => {
            drawerOpen = false;
            themeOpen = true;
          }}
        >
          <Icon name="theme" size={18} />
          <span>テーマ切替</span>
        </button>
        <a
          class="drawer-link"
          class:active={router.index === 5}
          href="/settings"
          onclick={() => (drawerOpen = false)}
        >
          <Icon name="settings" size={18} />
          <span>設定・クレジット</span>
        </a>
      </nav>
    </aside>
  {/if}

  <div class="content-col">
    <!-- 44px single-row context bar -->
    <div class="context-bar" role="region" aria-label="コンテキストバー">
      <div class="context-left">
        {#if showLabelTabs && labelsState.items.length > 0}
          <div class="label-tabs" role="tablist" aria-label="ラベル">
            {#each labelsState.items as lbl}
              <button
                type="button"
                role="tab"
                class="label-tab"
                class:active={labelsState.activeId === lbl.id}
                aria-selected={labelsState.activeId === lbl.id}
                onclick={() => (labelsState.activeId = lbl.id)}
              >
                <span>{lbl.name}</span>
                {#if lbl.job_count > 0}
                  <span class="tab-count tabular">{lbl.job_count}</span>
                {/if}
              </button>
            {/each}
            <button
              type="button"
              class="icon-btn"
              title="ラベルを追加"
              aria-label="ラベルを追加"
              onclick={openCreateLabel}
            >
              <Icon name="plus" size={15} />
            </button>
            {#if activeLabel}
              <button
                type="button"
                class="icon-btn"
                title="選択中のラベルを編集"
                aria-label="選択中のラベルを編集"
                onclick={openRenameLabel}
              >
                <Icon name="edit" size={14} />
              </button>
            {/if}
          </div>
        {:else}
          <h1 class="context-title">{currentTitle}</h1>
        {/if}
      </div>

      <div class="context-right">
        {#if holdState.standing && (holdState.standing.running > 0 || holdState.standing.queued > 0)}
          <span class="pill accent tabular">
            生成中 {holdState.standing.running} / 待機 {holdState.standing
              .queued}
          </span>
        {/if}
        {#if holdState.standing?.held}
          <span class="pill danger">
            一時停止中 ({holdState.standing.hold?.by})
          </span>
          <button type="button" class="quiet btn-sm" onclick={resumeHold}>
            再開
          </button>
        {/if}
        <button
          type="button"
          class="icon-btn"
          title="ショートカット (?)"
          aria-label="キーボードショートカット"
          onclick={() => (shortcutsOpen = true)}
        >
          <Icon name="keyboard" size={16} />
        </button>
      </div>
    </div>

    <main class="stage">
      {@render children()}
    </main>
  </div>
</div>

{#if themeOpen}
  <ThemeModal onclose={() => (themeOpen = false)} />
{/if}

{#if shortcutsOpen}
  <Modal
    title="キーボードショートカット"
    onclose={() => (shortcutsOpen = false)}
  >
    <dl class="shortcut-list">
      <div>
        <dt>?</dt>
        <dd>ショートカット一覧を開く / 閉じる</dd>
      </div>
      <div>
        <dt>Esc</dt>
        <dd>モーダル・メニューを閉じる</dd>
      </div>
    </dl>
  </Modal>
{/if}

{#if labelModalOpen}
  <Modal
    title={labelFormMode === "create" ? "ラベルを追加" : "ラベルを編集"}
    onclose={() => (labelModalOpen = false)}
  >
    <form class="label-form" onsubmit={submitLabel}>
      <label class="field">
        <span>ラベル名</span>
        <input
          type="text"
          bind:value={labelNameInput}
          maxlength="60"
          required
          placeholder="例: 本編1話"
        />
      </label>
      {#if labelError}
        <p class="alert" role="alert">{labelError}</p>
      {/if}
      <div class="modal-actions">
        {#if labelFormMode === "rename" && activeLabel && activeLabel.id !== "default"}
          <button
            type="button"
            class="danger"
            disabled={labelBusy}
            onclick={removeActiveLabel}
          >
            削除
          </button>
        {/if}
        <div class="spacer"></div>
        <button type="button" onclick={() => (labelModalOpen = false)}>
          キャンセル
        </button>
        <button type="submit" class="primary" disabled={labelBusy}>
          {labelFormMode === "create" ? "追加" : "保存"}
        </button>
      </div>
    </form>
  </Modal>
{/if}

<style lang="sass">
  .shell
    display: flex
    min-height: 100dvh
    width: 100%

  .rail
    position: fixed
    top: 0
    left: 0
    bottom: 0
    width: var(--rail-w)
    background: var(--c-wash-base)
    border-right: 1px solid var(--c-border-subtle)
    display: flex
    flex-direction: column
    align-items: center
    padding: 10px 6px
    gap: 8px
    z-index: 30

  .brand
    display: grid
    place-items: center
    width: 44px
    height: 44px
    border-radius: var(--radius-md)

  .rail-nav
    display: flex
    flex-direction: column
    align-items: center
    gap: 6px
    width: 100%
    flex: 1

  .rail-group
    display: flex
    flex-direction: column
    align-items: center
    gap: 4px
    width: 100%

  .rail-foot
    display: flex
    flex-direction: column
    align-items: center
    gap: 4px
    width: 100%

  .rail-sep
    width: 36px
    border: 0
    border-top: 1px solid var(--c-border-subtle)
    margin: 2px 0

  .rail-item
    width: 56px
    min-height: 46px
    padding: 5px 4px
    border: 1px solid transparent
    border-radius: var(--radius-md)
    display: flex
    flex-direction: column
    align-items: center
    justify-content: center
    gap: 2px
    color: var(--c-muted)
    font-size: 11px
    line-height: 1.15
    text-decoration: none

  .rail-item:hover
    background: var(--c-hover-1)
    color: var(--c-on-surface)
    text-decoration: none

  .rail-item.active
    background: var(--c-accent-subtle)
    color: var(--c-accent-ink)
    border-color: rgba(47, 181, 155, 0.25)

  .content-col
    margin-left: var(--rail-w)
    flex: 1
    min-width: 0
    display: flex
    flex-direction: column

  .context-bar
    position: sticky
    top: 0
    z-index: 20
    height: var(--header-h)
    background: var(--c-wash-raised)
    border-bottom: 1px solid var(--c-border-subtle)
    padding: 0 var(--sp-4)
    display: flex
    align-items: center
    justify-content: space-between
    gap: var(--sp-3)
    overflow: hidden

  .context-left
    display: flex
    align-items: center
    min-width: 0
    flex: 1
    overflow-x: auto
    scrollbar-width: none

  .context-left::-webkit-scrollbar
    display: none

  .context-right
    display: flex
    align-items: center
    gap: var(--sp-2)
    flex-shrink: 0

  .context-title
    margin: 0
    font-size: var(--fs-md)
    font-weight: 600
    white-space: nowrap

  .label-tabs
    display: flex
    align-items: center
    gap: 4px
    flex-wrap: nowrap

  .label-tab
    min-height: 30px
    padding: 4px 10px
    border: 1px solid transparent
    border-radius: var(--radius-sm)
    font-size: var(--fs-sm)
    color: var(--c-muted)
    white-space: nowrap

  .label-tab.active
    background: var(--c-accent-subtle)
    color: var(--c-accent-ink)
    border-color: rgba(47, 181, 155, 0.3)
    font-weight: 600

  .tab-count
    font-size: 11px
    opacity: 0.8

  .btn-sm
    min-height: 28px
    padding: 2px 8px
    font-size: var(--fs-xs)

  .stage
    flex: 1
    min-width: 0
    padding: var(--sp-4)

  .mobile-bar
    display: none

  .drawer-backdrop
    position: fixed
    inset: 0
    background: var(--c-scrim)
    border: 0
    border-radius: 0
    z-index: 40

  .drawer
    position: fixed
    top: 0
    left: 0
    bottom: 0
    width: 240px
    background: var(--c-wash-base)
    border-right: 1px solid var(--c-border)
    z-index: 50
    padding: var(--sp-3)
    display: flex
    flex-direction: column
    gap: var(--sp-3)

  .drawer-head
    display: flex
    align-items: center
    justify-content: space-between

  .drawer-brand
    font-weight: 700
    font-size: var(--fs-md)

  .drawer-nav
    display: flex
    flex-direction: column
    gap: 4px

  .drawer-section
    font-size: var(--fs-xs)
    color: var(--c-muted)
    padding: 8px 8px 2px

  .drawer-link
    display: flex
    align-items: center
    gap: 10px
    padding: 8px 10px
    border-radius: var(--radius-sm)
    border: 1px solid transparent
    color: var(--c-on-surface)
    text-decoration: none
    justify-content: flex-start

  .drawer-link.active
    background: var(--c-accent-subtle)
    color: var(--c-accent-ink)

  .shortcut-list
    margin: 0
    display: flex
    flex-direction: column
    gap: 10px

  .shortcut-list div
    display: flex
    align-items: center
    gap: 12px

  .shortcut-list dt
    min-width: 44px
    text-align: center
    padding: 2px 6px
    border: 1px solid var(--c-border)
    border-radius: var(--radius-sm)
    background: var(--c-wash-base)
    font-family: monospace
    font-size: var(--fs-xs)

  .shortcut-list dd
    margin: 0
    font-size: var(--fs-sm)

  .label-form
    display: flex
    flex-direction: column
    gap: var(--sp-3)

  .field
    display: flex
    flex-direction: column
    gap: 4px
    font-size: var(--fs-sm)

  .modal-actions
    display: flex
    align-items: center
    gap: var(--sp-2)

  .spacer
    flex: 1

  @media (max-width: 1023px)
    .rail
      display: none

    .shell
      flex-direction: column

    .mobile-bar
      position: sticky
      top: 0
      z-index: 30
      height: var(--mobile-bar-h)
      background: var(--c-wash-base)
      border-bottom: 1px solid var(--c-border-subtle)
      padding: 0 var(--sp-2)
      display: flex
      align-items: center
      gap: var(--sp-2)

    .mobile-brand
      display: inline-flex
      align-items: center
      gap: 6px
      font-weight: 700
      color: var(--c-on-surface)
      text-decoration: none

    .mobile-title
      margin-left: auto
      font-size: var(--fs-sm)
      color: var(--c-muted)
      white-space: nowrap
      overflow: hidden
      text-overflow: ellipsis

    .content-col
      margin-left: 0

    .context-bar
      top: var(--mobile-bar-h)
      padding: 0 var(--sp-2)

    .stage
      padding: var(--sp-3)
</style>
