export interface QuoteUpdate {
  instrument_id: string; bid_px: string; bid_sz: string;
  ask_px: string; ask_sz: string; mid: string; ts_ns: number;
}
export interface OrderUpdate {
  order_id: string; instrument_id: string; side: string; status: string;
  qty: string; filled_qty: string; avg_fill_px: string; ts_ns: number;
}
export interface PositionUpdate { instrument_id: string; net_qty: string; }

export type ServerMsg =
  | { type: "snapshot"; quotes: QuoteUpdate[]; orders: OrderUpdate[]; positions: PositionUpdate[] }
  | ({ type: "quote.update" } & QuoteUpdate)
  | ({ type: "order.update" } & OrderUpdate)
  | ({ type: "position.update" } & PositionUpdate)
  | { type: "pong" }
  | { type: "error"; message: string };

export type ClientMsg =
  | { type: "subscribe"; instruments: string[] }
  | { type: "ping" };

export interface MarketState {
  quotes: Record<string, QuoteUpdate>;
  orders: Record<string, OrderUpdate>;
  positions: Record<string, PositionUpdate>;
}
