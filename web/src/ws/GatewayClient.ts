import type { ServerMsg } from "../types";

export interface WebSocketLike {
  onopen: (() => void) | null;
  onmessage: ((e: { data: string }) => void) | null;
  onclose: (() => void) | null;
  send(data: string): void;
  close(): void;
}

export type Status = "connecting" | "open" | "closed";

export interface GatewayOpts {
  url: string;
  instruments: string[];
  onMessage: (m: ServerMsg) => void;
  onStatus: (s: Status) => void;
  pingMs?: number;
  backoffMs?: number;
  wsFactory?: (url: string) => WebSocketLike;
}

export class GatewayClient {
  private ws: WebSocketLike | null = null;
  private pingTimer: ReturnType<typeof setInterval> | null = null;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private stopped = false;
  private readonly pingMs: number;
  private readonly backoffMs: number;
  private readonly wsFactory: (url: string) => WebSocketLike;

  constructor(private opts: GatewayOpts) {
    this.pingMs = opts.pingMs ?? 20000;
    this.backoffMs = opts.backoffMs ?? 1000;
    this.wsFactory = opts.wsFactory ?? ((u) => new WebSocket(wsUrl(u)) as unknown as WebSocketLike);
  }

  start(): void {
    this.stopped = false;
    this.connect();
  }

  stop(): void {
    this.stopped = true;
    this.clearTimers();
    this.ws?.close();
    this.ws = null;
  }

  private connect(): void {
    this.opts.onStatus("connecting");
    const ws = this.wsFactory(this.opts.url);
    this.ws = ws;
    ws.onopen = () => {
      this.opts.onStatus("open");
      ws.send(JSON.stringify({ type: "subscribe", instruments: this.opts.instruments }));
      this.pingTimer = setInterval(() => ws.send(JSON.stringify({ type: "ping" })), this.pingMs);
    };
    ws.onmessage = (e) => {
      try { this.opts.onMessage(JSON.parse(e.data) as ServerMsg); } catch { /* ignore malformed */ }
    };
    ws.onclose = () => {
      this.clearTimers();
      this.opts.onStatus("closed");
      if (!this.stopped) this.reconnectTimer = setTimeout(() => this.connect(), this.backoffMs);
    };
  }

  private clearTimers(): void {
    if (this.pingTimer) { clearInterval(this.pingTimer); this.pingTimer = null; }
    if (this.reconnectTimer) { clearTimeout(this.reconnectTimer); this.reconnectTimer = null; }
  }
}

function wsUrl(path: string): string {
  if (path.startsWith("ws://") || path.startsWith("wss://")) return path;
  const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
  return `${proto}//${window.location.host}${path}`;
}
