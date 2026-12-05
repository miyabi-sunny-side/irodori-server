import { describe, expect, it } from "vitest";

import { matchRoute, routes } from "./routes";

describe("routes", () => {
  it("matches all studio pages and legacy aliases", () => {
    expect(matchRoute("/").index).toBe(0);
    expect(matchRoute("/scripts").index).toBe(1);
    expect(matchRoute("/voices").index).toBe(2);
    expect(matchRoute("/references").index).toBe(2);
    expect(matchRoute("/dictionary").index).toBe(3);
    expect(matchRoute("/history").index).toBe(4);
    expect(matchRoute("/settings").index).toBe(5);
    expect(matchRoute("/credits").index).toBe(5);
    expect(matchRoute("/unknown").index).toBe(0);
    expect(routes).toHaveLength(6);
  });
});
