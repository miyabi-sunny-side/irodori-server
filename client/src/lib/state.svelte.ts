// Shared studio state across pages: engines info, labels, hold standing, voices, playback volume.

import {
  api,
  ApiError,
  type HoldStanding,
  type Info,
  type Label,
  type Voice,
} from "./api";
import { parseVolume } from "./create";

const VOLUME_KEY = "voice-desk:playback-volume";
const LEGACY_VOLUME_KEY = "irodori-server:playback-volume";

export const info = $state<{
  value: Info | null;
  error: string;
  loading: boolean;
}>({ value: null, error: "", loading: false });

export const labelsState = $state<{
  items: Label[];
  activeId: string;
  loading: boolean;
}>({ items: [], activeId: "default", loading: false });

export const holdState = $state<{
  standing: HoldStanding | null;
}>({ standing: null });

export const voicesState = $state<{
  items: Voice[];
}>({ items: [] });

function readVolume(): number {
  try {
    return parseVolume(
      window.localStorage.getItem(VOLUME_KEY) ??
        window.localStorage.getItem(LEGACY_VOLUME_KEY),
    );
  } catch {
    return parseVolume(null);
  }
}

export const playback = $state({ volume: readVolume() });

export function saveVolume(volume: number): void {
  playback.volume = volume;
  try {
    window.localStorage.setItem(VOLUME_KEY, String(volume));
  } catch {
    // Private browsing may disable storage; the slider still works now.
  }
}

export async function loadInfo(force = false): Promise<void> {
  if (info.loading || (info.value && !force)) {
    return;
  }
  info.loading = true;
  info.error = "";
  try {
    info.value = await api.info();
  } catch (error) {
    info.error =
      error instanceof ApiError
        ? error.message
        : "サーバーの設定を読み込めませんでした。";
  } finally {
    info.loading = false;
  }
}

export async function loadLabels(): Promise<void> {
  labelsState.loading = true;
  try {
    const res = await api.labels();
    labelsState.items = res.labels ?? [];
    if (
      labelsState.items.length > 0 &&
      !labelsState.items.some((l) => l.id === labelsState.activeId)
    ) {
      labelsState.activeId = labelsState.items[0].id;
    }
  } catch {
    // Keep existing list on transient errors.
  } finally {
    labelsState.loading = false;
  }
}

export async function loadHold(): Promise<void> {
  try {
    holdState.standing = await api.getHold();
  } catch {
    // Ignore transient poll failure.
  }
}

export async function loadVoices(): Promise<void> {
  try {
    const res = await api.voices();
    voicesState.items = res.voices ?? [];
  } catch {
    // Ignore transient error.
  }
}
