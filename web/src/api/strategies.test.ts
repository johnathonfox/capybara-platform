import { describe, it, expect, beforeEach, vi } from "vitest";
import {
  listStrategies, getStrategy, listPromotions, violationKind, violationDetail,
  type ViolationJson,
} from "./strategies";
import { setCsrf } from "./csrf";

function ok(body: unknown) {
  return { ok: true, status: 200, json: async () => body, text: async () => JSON.stringify(body) } as Response;
}

describe("strategies api", () => {
  beforeEach(() => { setCsrf(null); vi.restoreAllMocks(); });

  it("listStrategies builds /strategies?status=<s> with no csrf header", async () => {
    const spy = vi.spyOn(globalThis, "fetch").mockResolvedValue(ok([]));
    await listStrategies("approved");
    expect(spy.mock.calls[0][0]).toBe("/strategies?status=approved");
    const init = spy.mock.calls[0][1] as RequestInit;
    expect((init.headers as Record<string, string>)["x-csrf-token"]).toBeUndefined();
  });

  it("getStrategy builds /strategies/{id}, encoding the id", async () => {
    const spy = vi.spyOn(globalThis, "fetch").mockResolvedValue(ok([]));
    await getStrategy("btc reversion/v1");
    expect(spy.mock.calls[0][0]).toBe("/strategies/btc%20reversion%2Fv1");
  });

  it("listPromotions builds /strategies/{id}/promotions", async () => {
    const spy = vi.spyOn(globalThis, "fetch").mockResolvedValue(ok([]));
    await listPromotions("btc-reversion-v1");
    expect(spy.mock.calls[0][0]).toBe("/strategies/btc-reversion-v1/promotions");
  });

  it("violationKind/violationDetail unwrap the externally-tagged wire shape", () => {
    const v: ViolationJson = {
      StatedNeqRecomputed: { metric: "RiskReward", stated: "2.5", recomputed: "1.37", enforce: true },
    };
    expect(violationKind(v)).toBe("StatedNeqRecomputed");
    expect(violationDetail(v)).toMatchObject({ stated: "2.5", recomputed: "1.37" });
  });

  it("violationKind falls back to 'violation' for an empty object", () => {
    expect(violationKind({})).toBe("violation");
    expect(violationDetail({})).toEqual({});
  });
});
