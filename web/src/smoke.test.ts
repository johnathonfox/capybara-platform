import { describe, it, expect } from "vitest";

describe("toolchain", () => {
  it("runs vitest with jsdom", () => {
    const el = document.createElement("div");
    el.textContent = "ok";
    expect(el.textContent).toBe("ok");
  });
});
