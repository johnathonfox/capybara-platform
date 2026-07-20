import { describe, it, expect } from "vitest";
import { emptyState, reduce } from "./reducer";
import type { QuoteUpdate, OrderUpdate, PositionUpdate, ServerMsg } from "../types";

const q = (id: string, bid: string): QuoteUpdate => ({
  instrument_id: id, bid_px: bid, bid_sz: "1", ask_px: "2", ask_sz: "1", mid: "", ts_ns: 1,
});
const o = (id: string, status: string): OrderUpdate => ({
  order_id: id, instrument_id: "AAPL.US", side: "buy", status, qty: "10", filled_qty: "0", avg_fill_px: "0", ts_ns: 1,
});
const p = (id: string, net: string): PositionUpdate => ({ instrument_id: id, net_qty: net });

describe("reduce", () => {
  it("snapshot replaces all maps", () => {
    const seeded = reduce(emptyState, { type: "quote.update", ...q("SPY.US", "5") } as ServerMsg);
    const s = reduce(seeded, {
      type: "snapshot", quotes: [q("AAPL.US", "100")], orders: [o("o1", "new")], positions: [p("AAPL.US", "10")],
    } as ServerMsg);
    expect(Object.keys(s.quotes)).toEqual(["AAPL.US"]); // SPY replaced away
    expect(s.orders["o1"].status).toBe("new");
    expect(s.positions["AAPL.US"].net_qty).toBe("10");
  });

  it("quote.update upserts latest-wins and keeps strings", () => {
    let s = reduce(emptyState, { type: "quote.update", ...q("AAPL.US", "100") } as ServerMsg);
    s = reduce(s, { type: "quote.update", ...q("AAPL.US", "101") } as ServerMsg);
    expect(s.quotes["AAPL.US"].bid_px).toBe("101");
    expect(typeof s.quotes["AAPL.US"].bid_px).toBe("string");
  });

  it("order.update upserts by order_id", () => {
    let s = reduce(emptyState, { type: "order.update", ...o("o1", "new") } as ServerMsg);
    s = reduce(s, { type: "order.update", ...o("o1", "filled") } as ServerMsg);
    expect(s.orders["o1"].status).toBe("filled");
  });

  it("position.update replaces net_qty", () => {
    let s = reduce(emptyState, { type: "position.update", ...p("AAPL.US", "10") } as ServerMsg);
    s = reduce(s, { type: "position.update", ...p("AAPL.US", "-5") } as ServerMsg);
    expect(s.positions["AAPL.US"].net_qty).toBe("-5");
  });

  it("pong and unknown types do not change state", () => {
    const s = reduce(emptyState, { type: "pong" } as ServerMsg);
    expect(s).toBe(emptyState);
    const s2 = reduce(emptyState, { type: "bogus" } as unknown as ServerMsg);
    expect(s2).toBe(emptyState);
  });

  it("does not mutate the input state", () => {
    const s = reduce(emptyState, { type: "quote.update", ...q("AAPL.US", "100") } as ServerMsg);
    expect(emptyState.quotes).toEqual({});
    expect(s).not.toBe(emptyState);
  });
});
