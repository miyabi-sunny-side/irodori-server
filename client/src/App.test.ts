import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/svelte";
import { afterEach, describe, expect, it, vi } from "vitest";

import App from "./App.svelte";

const INFO = {
  engines: [
    {
      id: "irodori",
      label: "Irodori-TTS",
      available: true,
      models: [{ id: "Aratako/Irodori-TTS-v4.1-Small", label: "標準" }],
      default_model: "Aratako/Irodori-TTS-v4.1-Small",
      capabilities: { voice_design: true, reference_clone: true },
      presets: [],
      builtin_presets: [],
      custom_presets: [],
      error: null,
    },
    {
      id: "mio-tts",
      label: "MioTTS",
      available: true,
      models: [{ id: "MioTTS-1.2B-Q8_0.gguf", label: "1.2B" }],
      default_model: "MioTTS-1.2B-Q8_0.gguf",
      capabilities: { presets: true, reference_clone: true },
      presets: ["jp_female"],
      builtin_presets: ["jp_female"],
      custom_presets: [],
      error: null,
    },
  ],
  models: [{ id: "Aratako/Irodori-TTS-v4.1-Small", label: "標準" }],
  modes: [{ id: "design", label: "ボイスデザイン" }],
  devices: ["cpu"],
  precisions: { cpu: ["fp32"] },
  max_candidates: 32,
  emoji_groups: [],
};

describe("App", () => {
  afterEach(() => {
    cleanup();
    vi.unstubAllGlobals();
    window.history.replaceState(null, "", "/");
  });

  it("renders the left icon rail shell and navigates between routes", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn<typeof fetch>().mockImplementation((input) => {
        const url = String(input);
        let payload: unknown = {};
        if (url === "/api/info") payload = INFO;
        else if (url === "/api/labels")
          payload = {
            labels: [
              {
                id: "default",
                name: "既定",
                position: 0,
                created_at: "",
                job_count: 0,
              },
            ],
          };
        else if (url === "/api/hold")
          payload = {
            held: false,
            hold: null,
            idle: true,
            queued: 0,
            running: 0,
          };
        else if (url === "/api/voices") payload = { voices: [] };
        else if (url === "/api/references") payload = { references: [] };
        else if (url.startsWith("/api/jobs")) payload = { jobs: [] };
        else if (url === "/api/generations")
          payload = { generations: [], file_errors: [] };
        else if (url === "/api/dictionary") payload = { entries: [] };
        return Promise.resolve(
          new Response(JSON.stringify(payload), { status: 200 }),
        );
      }),
    );

    window.history.replaceState(null, "", "/history");
    render(App);

    await waitFor(() =>
      expect(screen.getByText("まだ生成した音声はありません。")).toBeTruthy(),
    );

    const nav = screen.getByRole("complementary", {
      name: "メインナビゲーション",
    });
    const homeLink = nav.querySelector('a[href="/"]') as HTMLElement;
    await fireEvent.click(homeLink);
    expect(window.location.pathname).toBe("/");
    await waitFor(() =>
      expect(screen.getByText("生成をキューに追加")).toBeTruthy(),
    );
  });
});
