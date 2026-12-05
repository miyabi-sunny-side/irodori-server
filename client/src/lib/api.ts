// Typed access to the voice-desk JSON API.

export interface ModelOption {
  id: string;
  label: string;
  steps?: number;
  meanflow?: boolean;
  quantized?: boolean;
  min_cuda_capability?: [number, number] | null;
  engine?: string;
  default?: boolean;
}

export interface EngineStatus {
  id: string;
  label: string;
  available: boolean;
  models: ModelOption[];
  default_model: string | null;
  capabilities: Record<string, boolean>;
  presets: string[];
  builtin_presets: string[];
  custom_presets: string[];
  error: string | null;
}

export interface EmojiGroup {
  category: string;
  emojis: string[];
}

export interface Info {
  engines?: EngineStatus[];
  models: ModelOption[];
  modes: { id: string; label: string }[];
  devices: string[];
  precisions: Record<string, string[]>;
  cuda_capability?: [number, number] | null;
  max_candidates: number;
  emoji_groups: EmojiGroup[];
}

export type GenerateRequest = Record<string, unknown>;

export interface MioLlmParams {
  temperature?: number;
  top_p?: number;
  max_tokens?: number;
  repetition_penalty?: number;
  presence_penalty?: number;
  frequency_penalty?: number;
}

export interface Voice {
  id: number;
  created_at: string;
  name: string;
  engine: string;
  model: string;
  caption: string;
  preset_id: string;
  engine_params: Record<string, unknown>;
  source_generation_id: number | null;
  revision: number;
  audio_url: string;
}

export interface Generation {
  id: number;
  batch: string;
  candidate: number;
  created_at: string;
  text: string;
  text_applied: string;
  mode: string;
  caption: string;
  reference_ids: number[];
  engine?: string;
  model: string;
  label_id?: string;
  seed: string | null;
  speed: number;
  params: Record<string, unknown>;
  log: string;
  audio_url: string;
  saved: boolean;
  character: string | null;
  voice_id: number | null;
  scripted: boolean;
  favorite: boolean;
}

export interface FileError {
  created_at: string;
  path: string;
  error: string;
}

export interface ReferenceAudio {
  id: number;
  created_at?: string;
  name: string;
  audio_url: string;
}

export interface DictionaryEntry {
  word: string;
  reading: string;
}

export interface Label {
  id: string;
  name: string;
  position: number;
  created_at: string;
  job_count: number;
}

export interface TakeRecord {
  id: string;
  job_id: string;
  position: number;
  created_at: string;
  engine: string;
  model: string;
  preset_id: string;
  seed: string | null;
  params: Record<string, unknown>;
  status: "queued" | "running" | "done" | "failed" | "canceled";
  error: string;
  generation_id: number | null;
  audio_url: string | null;
  favorite: boolean;
}

export interface JobRecord {
  id: string;
  label_id: string;
  created_at: string;
  text: string;
  voice_id: number | null;
  character: string | null;
  mode: string;
  caption: string;
  reference_ids: number[];
  source_generation_id: number | null;
  dictionary_enabled: boolean;
  speed: number;
  silence: number;
  base_params: Record<string, unknown>;
  adopted_take_id: string | null;
  takes: TakeRecord[];
}

export interface HoldRecord {
  by: string;
  reason: string;
  since: string;
  until: string | null;
}

export interface HoldStanding {
  held: boolean;
  hold: HoldRecord | null;
  idle: boolean;
  queued: number;
  running: number;
}

export interface TakeTargetInput {
  engine?: string;
  model?: string;
  preset_id?: string;
  count?: number;
  seed?: string;
  llm?: MioLlmParams;
}

export interface ScriptSummary {
  id: string;
  label_id: string;
  title: string;
  revision: number;
  card_count: number;
  created_at: string;
  updated_at: string;
}

export interface ScriptCardDoc {
  id: string;
  text: string;
  voice_id: number | null;
  speed: number;
  silence: number;
  engine?: string;
  model?: string;
  preset_id?: string;
  caption?: string;
}

export interface ScriptDoc {
  cards: ScriptCardDoc[];
  settings?: Record<string, unknown>;
  dictionary_enabled: boolean;
  options: { inherit: boolean; pattern: string; txt: boolean };
}

export interface ScriptCardStatus {
  id: string;
  status: "empty" | "idle" | "queued" | "running" | "done" | "stale" | "failed";
  stale: boolean;
  adopted_take_id: string | null;
  generation_id: number | null;
  audio_url: string | null;
  job: JobRecord | null;
}

export interface MultiScriptState {
  id: string;
  label_id: string;
  title: string;
  revision: number;
  created_at: string;
  updated_at: string;
  script: ScriptDoc;
  cards: ScriptCardStatus[];
}

export class ApiError extends Error {
  status: number;
  log?: string;

  constructor(status: number, message: string, log?: string) {
    super(message);
    this.status = status;
    this.log = log;
  }
}

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, init);
  if (response.status === 204) {
    return undefined as T;
  }
  const text = await response.text();
  let data: Record<string, unknown> | null = null;
  if (text) {
    try {
      data = JSON.parse(text) as Record<string, unknown>;
    } catch {
      data = null;
    }
  }
  if (!response.ok) {
    const message =
      (typeof data?.error === "string" && data.error) ||
      `通信エラー (${response.status})`;
    const log = typeof data?.log === "string" ? data.log : undefined;
    throw new ApiError(response.status, message, log);
  }
  return data as T;
}

function jsonInit(method: string, body?: unknown): RequestInit {
  return {
    method,
    headers: { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  };
}

export const api = {
  info: () => request<Info>("/api/info"),

  // Labels
  labels: () => request<{ labels: Label[] }>("/api/labels"),
  createLabel: (name: string) =>
    request<Label>("/api/labels", jsonInit("POST", { name })),
  renameLabel: (id: string, name: string) =>
    request<Label>(
      `/api/labels/${encodeURIComponent(id)}`,
      jsonInit("PATCH", { name }),
    ),
  reorderLabels: (ids: string[]) =>
    request<{ labels: Label[] }>("/api/labels/order", jsonInit("PUT", { ids })),
  deleteLabel: (id: string) =>
    request<void>(`/api/labels/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),

  // Jobs & Takes
  jobs: (label?: string) =>
    request<{ jobs: JobRecord[] }>(
      label ? `/api/jobs?label=${encodeURIComponent(label)}` : "/api/jobs",
    ),
  createJob: (body: Record<string, unknown>) =>
    request<JobRecord>("/api/jobs", jsonInit("POST", body)),
  getJob: (id: string) =>
    request<JobRecord>(`/api/jobs/${encodeURIComponent(id)}`),
  deleteJob: (id: string) =>
    request<void>(`/api/jobs/${encodeURIComponent(id)}`, { method: "DELETE" }),
  addTakes: (jobId: string, body: Record<string, unknown>) =>
    request<JobRecord>(
      `/api/jobs/${encodeURIComponent(jobId)}/takes`,
      jsonInit("POST", body),
    ),
  adoptTake: (jobId: string, takeId: string | null) =>
    request<JobRecord>(
      `/api/jobs/${encodeURIComponent(jobId)}/adopt`,
      jsonInit("POST", { take_id: takeId }),
    ),
  settleJob: (jobId: string) =>
    request<{ removed: number; job: JobRecord }>(
      `/api/jobs/${encodeURIComponent(jobId)}/settle`,
      { method: "POST" },
    ),
  cancelTake: (takeId: string) =>
    request<TakeRecord>(`/api/takes/${encodeURIComponent(takeId)}/cancel`, {
      method: "POST",
    }),
  retake: (takeId: string) =>
    request<TakeRecord>(`/api/takes/${encodeURIComponent(takeId)}/retake`, {
      method: "POST",
    }),
  setTakeFavorite: (takeId: string, favorite: boolean) =>
    request<TakeRecord>(
      `/api/takes/${encodeURIComponent(takeId)}/favorite`,
      jsonInit("PUT", { favorite }),
    ),
  deleteTake: (takeId: string) =>
    request<void>(`/api/takes/${encodeURIComponent(takeId)}`, {
      method: "DELETE",
    }),

  // Hold
  getHold: () => request<HoldStanding>("/api/hold"),
  putHold: (by: string, reason: string, minutes?: number | null) =>
    request<HoldStanding>(
      "/api/hold",
      jsonInit("PUT", { by, reason, minutes: minutes ?? null }),
    ),
  deleteHold: (by?: string) =>
    request<HoldStanding>(
      by ? `/api/hold?by=${encodeURIComponent(by)}` : "/api/hold",
      { method: "DELETE" },
    ),

  // Multi-scripts
  scripts: (label?: string) =>
    request<{ scripts: ScriptSummary[] }>(
      label
        ? `/api/scripts?label=${encodeURIComponent(label)}`
        : "/api/scripts",
    ),
  createScript: (body: {
    label_id?: string;
    title?: string;
    copy_from?: string;
  }) => request<MultiScriptState>("/api/scripts", jsonInit("POST", body)),
  getScriptById: (id: string) =>
    request<MultiScriptState>(`/api/scripts/${encodeURIComponent(id)}`),
  putScriptById: (
    id: string,
    body: { revision: number; title?: string; script: ScriptDoc },
  ) =>
    request<MultiScriptState>(
      `/api/scripts/${encodeURIComponent(id)}`,
      jsonInit("PUT", body),
    ),
  deleteScriptById: (id: string) =>
    request<void>(`/api/scripts/${encodeURIComponent(id)}`, {
      method: "DELETE",
    }),
  generateScriptCards: (
    id: string,
    body?: { card_ids?: string[]; count?: number; targets?: TakeTargetInput[] },
  ) =>
    request<{ queued: string[]; state: MultiScriptState }>(
      `/api/scripts/${encodeURIComponent(id)}/generate`,
      jsonInit("POST", body ?? {}),
    ),
  addCardTakes: (
    scriptId: string,
    cardId: string,
    body: Record<string, unknown>,
  ) =>
    request<{ job: JobRecord }>(
      `/api/scripts/${encodeURIComponent(scriptId)}/cards/${encodeURIComponent(cardId)}/takes`,
      jsonInit("POST", body),
    ),
  adoptCardTake: (scriptId: string, cardId: string, takeId: string | null) =>
    request<{ job: JobRecord }>(
      `/api/scripts/${encodeURIComponent(scriptId)}/cards/${encodeURIComponent(cardId)}/adopt`,
      jsonInit("POST", { take_id: takeId }),
    ),
  settleCardTakes: (scriptId: string, cardId: string) =>
    request<{ removed: number; job: JobRecord }>(
      `/api/scripts/${encodeURIComponent(scriptId)}/cards/${encodeURIComponent(cardId)}/settle`,
      { method: "POST" },
    ),
  scriptPlaylist: (scriptId: string) =>
    request<{
      tracks: {
        card_id: string;
        take_id: string;
        generation_id: number;
        audio_url: string;
        text: string;
      }[];
    }>(`/api/scripts/${encodeURIComponent(scriptId)}/playlist`),

  // Voices & References & MioTTS Presets
  voices: () => request<{ voices: Voice[] }>("/api/voices"),
  addVoice: (body: Record<string, unknown>) =>
    request<Voice>("/api/voices", jsonInit("POST", body)),
  renameVoice: (id: number, name: string, revision: number) =>
    request<Voice>(`/api/voices/${id}`, jsonInit("PATCH", { name, revision })),
  deleteVoice: (id: number) =>
    request<void>(`/api/voices/${id}`, { method: "DELETE" }),
  references: () =>
    request<{ references: ReferenceAudio[] }>("/api/references"),
  uploadReference: (file: File) => {
    const body = new FormData();
    body.append("file", file);
    return request<ReferenceAudio>("/api/references", { method: "POST", body });
  },
  mioPresets: () =>
    request<{ presets: string[]; builtin: string[]; custom: string[] }>(
      "/api/engines/mio-tts/presets",
    ),
  saveMioPreset: (presetId: string, file: File) => {
    const body = new FormData();
    body.append("preset_id", presetId);
    body.append("file", file);
    return request<{ presets: string[]; custom: string[] }>(
      "/api/engines/mio-tts/presets",
      { method: "POST", body },
    );
  },
  saveMioPresetFromAudio: (body: {
    preset_id: string;
    generation_id?: number;
    reference_id?: number;
  }) =>
    request<{ presets: string[]; custom: string[] }>(
      "/api/engines/mio-tts/presets/from-audio",
      jsonInit("POST", body),
    ),
  deleteMioPreset: (presetId: string) =>
    request<{ deleted: string; presets: string[]; custom: string[] }>(
      `/api/engines/mio-tts/presets/${encodeURIComponent(presetId)}`,
      { method: "DELETE" },
    ),

  // Generations & Dictionary & Unload
  generate: (body: Record<string, unknown>) =>
    request<{ generations: Generation[]; log: string }>(
      "/api/generate",
      jsonInit("POST", body),
    ),
  generations: () =>
    request<{ generations: Generation[]; file_errors: FileError[] }>(
      "/api/generations",
    ),
  deleteGeneration: (id: number) =>
    request<void>(`/api/generations/${id}`, { method: "DELETE" }),
  setFavorite: (id: number, favorite: boolean) =>
    request<Generation>(
      `/api/generations/${id}/favorite`,
      jsonInit("PUT", { favorite }),
    ),
  cleanupGenerations: () =>
    request<{ deleted: number }>("/api/generations/cleanup", {
      method: "POST",
    }),
  dictionary: () => request<{ entries: DictionaryEntry[] }>("/api/dictionary"),
  putDictionary: (word: string, reading: string) =>
    request<{ message: string; entries: DictionaryEntry[] }>(
      "/api/dictionary",
      jsonInit("PUT", { word, reading }),
    ),
  deleteDictionary: (word: string) =>
    request<{ message: string; entries: DictionaryEntry[] }>(
      `/api/dictionary/${encodeURIComponent(word)}`,
      { method: "DELETE" },
    ),
  previewDictionary: (text: string, enabled: boolean) =>
    request<{ text: string }>(
      "/api/dictionary/preview",
      jsonInit("POST", { text, enabled }),
    ),
  unload: (engine?: string) =>
    request<{ message: string; unloaded?: string[] }>(
      "/api/unload",
      engine ? jsonInit("POST", { engine }) : { method: "POST" },
    ),
};
