import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { GatewayClient, type WebSocketLike } from "./GatewayClient";
import type { ServerMsg } from "../types";

class FakeWs implements WebSocketLike {
  static last: FakeWs | null = null;
  onopen: (() => void) | null = null;
  onmessage: ((e: { data: string }) => void) | null = null;
  onclose: (() => void) | null = null;
  sent: string[] = [];
  closed = false;
  constructor(public url: string) { FakeWs.last = this; }
  send(d: string) { this.sent.push(d); }
  close() { this.closed = true; this.onclose?.(); }
  open() { this.onopen?.(); }
  emit(msg: ServerMsg) { this.onmessage?.({ data: JSON.stringify(msg) }); }
}

describe("GatewayClient", () => {
  beforeEach(() => { vi.useFakeTimers(); FakeWs.last = null; });
  afterEach(() => { vi.useRealTimers(); });

  function make() {
    const msgs: ServerMsg[] = [];
    const statuses: string[] = [];
    const c = new GatewayClient({
      url: "/ws", instruments: ["AAPL.US"],
      onMessage: (m) => msgs.push(m),
      onStatus: (s) => statuses.push(s),
      pingMs: 1000, backoffMs: 500,
      wsFactory: (u) => new FakeWs(u),
    });
    return { c, msgs, statuses };
  }

  it("subscribes on open and forwards messages", () => {
    const { c, msgs } = make();
    c.start();
    FakeWs.last!.open();
    expect(JSON.parse(FakeWs.last!.sent[0])).toEqual({ type: "subscribe", instruments: ["AAPL.US"] });
    FakeWs.last!.emit({ type: "quote.update", instrument_id: "AAPL.US", bid_px: "1", bid_sz: "1", ask_px: "1", ask_sz: "1", mid: "", ts_ns: 1 } as ServerMsg);
    expect(msgs).toHaveLength(1);
    c.stop();
  });

  it("pings on the interval", () => {
    const { c } = make();
    c.start();
    FakeWs.last!.open();
    FakeWs.last!.sent = [];
    vi.advanceTimersByTime(1000);
    expect(JSON.parse(FakeWs.last!.sent[0])).toEqual({ type: "ping" });
    c.stop();
  });

  it("reconnects and re-subscribes after a close", () => {
    const { c, statuses } = make();
    c.start();
    const first = FakeWs.last!;
    first.open();
    first.close();
    expect(statuses).toContain("closed");
    vi.advanceTimersByTime(500);
    expect(FakeWs.last).not.toBe(first); // new socket
    FakeWs.last!.open();
    expect(JSON.parse(FakeWs.last!.sent[0])).toEqual({ type: "subscribe", instruments: ["AAPL.US"] });
    c.stop();
  });

  it("stop() closes and prevents reconnect", () => {
    const { c } = make();
    c.start();
    const first = FakeWs.last!;
    first.open();
    c.stop();
    vi.advanceTimersByTime(2000);
    expect(FakeWs.last).toBe(first); // no new socket created
  });
});
