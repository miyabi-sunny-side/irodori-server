import { cleanup, render } from "@testing-library/svelte";
import { afterEach, describe, expect, it } from "vitest";

import Icon, { type IconName } from "./Icon.svelte";

const NAMES: IconName[] = [
  "wave",
  "script",
  "voices",
  "book",
  "history",
  "settings",
  "theme",
  "menu",
  "close",
  "play",
  "stop",
  "plus",
  "check",
  "star",
  "trash",
];

describe("Icon", () => {
  afterEach(() => cleanup());

  it("renders accessible decorative SVG for each icon name", () => {
    for (const name of NAMES) {
      const { container, unmount } = render(Icon, { props: { name } });
      const svg = container.querySelector("svg");
      expect(svg?.getAttribute("aria-hidden")).toBe("true");
      expect(svg?.children.length).toBeGreaterThan(0);
      unmount();
    }
  });
});
