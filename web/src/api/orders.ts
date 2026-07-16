import { request } from "./client";

export interface TakeProfit { limit_price: string; }
export interface StopLoss { stop_price: string; limit_price?: string; }

export interface OrderRequest {
  instrument_id: string;
  side: string;
  order_type: string;
  order_class?: string;
  qty?: string;
  notional?: string;
  limit_price?: string;
  stop_price?: string;
  take_profit?: TakeProfit;
  stop_loss?: StopLoss;
  time_in_force: string;
}

export function placeOrder(req: OrderRequest): Promise<unknown> {
  return request<unknown>("/orders", { method: "POST", body: req, csrf: true });
}

export function closePosition(instrumentId: string): Promise<unknown> {
  return request<unknown>(`/positions/${encodeURIComponent(instrumentId)}/close`, { method: "POST", csrf: true });
}
