import { describe, it, expect, beforeEach, vi } from "vitest";
import { login, me } from "./auth";
import { getCsrf, setCsrf } from "./csrf";

function ok(body: unknown) {
  return { ok: true, status: 200, json: async () => body, text: async () => JSON.stringify(body) } as Response;
}

describe("auth", () => {
  beforeEach(() => { setCsrf(null); vi.restoreAllMocks(); });

  it("login stores the csrf token from the body", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(ok({ username: "a", role: "admin", csrf_token: "TOK" }));
    const r = await login({ username: "a", password: "b", code: "123456" });
    expect(r.role).toBe("admin");
    expect(getCsrf()).toBe("TOK");
  });

  it("me returns the session identity", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(ok({ username: "a", role: "admin" }));
    const r = await me();
    expect(r.username).toBe("a");
  });
});
