import type { MarketState, ServerMsg } from "../types";

export const emptyState: MarketState = { quotes: {}, orders: {}, positions: {} };

export function reduce(state: MarketState, msg: ServerMsg): MarketState {
  switch (msg.type) {
    case "snapshot": {
      const quotes: MarketState["quotes"] = {};
      for (const q of msg.quotes) quotes[q.instrument_id] = q;
      const orders: MarketState["orders"] = {};
      for (const o of msg.orders) orders[o.order_id] = o;
      const positions: MarketState["positions"] = {};
      for (const p of msg.positions) positions[p.instrument_id] = p;
      return { quotes, orders, positions };
    }
    case "quote.update": {
      const { type: _t, ...q } = msg;
      return { ...state, quotes: { ...state.quotes, [q.instrument_id]: q } };
    }
    case "order.update": {
      const { type: _t, ...o } = msg;
      return { ...state, orders: { ...state.orders, [o.order_id]: o } };
    }
    case "position.update": {
      const { type: _t, ...p } = msg;
      return { ...state, positions: { ...state.positions, [p.instrument_id]: p } };
    }
    default:
      return state;
  }
}
