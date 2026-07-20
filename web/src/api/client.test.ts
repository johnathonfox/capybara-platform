import { describe, it, expect, beforeEach, vi } from "vitest";
import { request, ApiError } from "./client";
import { setCsrf, getCsrf } from "./csrf";

function mockFetchOnce(status: number, body: unknown, ok = status < 400) {
  return {
    ok, status,
    json: async () => body,
    text: async () => JSON.stringify(body),
  } as Response;
}

describe("request", () => {
  beforeEach(() => { setCsrf(null); vi.restoreAllMocks(); });

  it("attaches x-csrf-token on unsafe methods", async () => {
    setCsrf("TOK");
    const spy = vi.spyOn(globalThis, "fetch").mockResolvedValue(mockFetchOnce(200, { ok: true }));
    await request("/orders", { method: "POST", body: { a: 1 }, csrf: true });
    const init = spy.mock.calls[0][1] as RequestInit;
    expect((init.headers as Record<string, string>)["x-csrf-token"]).toBe("TOK");
    expect((init.headers as Record<string, string>)["content-type"]).toBe("application/json");
    expect(init.body).toBe(JSON.stringify({ a: 1 }));
  });

  it("throws ApiError with code on non-2xx", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue(mockFetchOnce(401, { error: "invalid credentials" }));
    await expect(request("/auth/me")).rejects.toMatchObject({ status: 401 } as ApiError);
  });

  it("on csrf 403 refetches /auth/csrf once and retries", async () => {
    setCsrf("OLD");
    const spy = vi.spyOn(globalThis, "fetch")
      .mockResolvedValueOnce(mockFetchOnce(403, { error: "csrf" }))
      .mockResolvedValueOnce(mockFetchOnce(200, { csrf_token: "NEW" }))
      .mockResolvedValueOnce(mockFetchOnce(200, { ok: true }));
    const res = await request<{ ok: boolean }>("/orders", { method: "POST", body: {}, csrf: true });
    expect(res.ok).toBe(true);
    expect(getCsrf()).toBe("NEW");
    // third call carried the refreshed token
    const third = spy.mock.calls[2][1] as RequestInit;
    expect((third.headers as Record<string, string>)["x-csrf-token"]).toBe("NEW");
  });

  it("returns undefined for 204", async () => {
    vi.spyOn(globalThis, "fetch").mockResolvedValue({ ok: true, status: 204, json: async () => { throw new Error("no body"); }, text: async () => "" } as unknown as Response);
    const res = await request<void>("/auth/logout", { method: "POST", csrf: true });
    expect(res).toBeUndefined();
  });
});
