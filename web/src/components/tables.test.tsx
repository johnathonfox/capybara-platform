import { describe, it, expect, vi } from "vitest";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QuotesTable } from "./QuotesTable";
import { PositionsTable } from "./PositionsTable";
import { OrdersBlotter } from "./OrdersBlotter";
import type { QuoteUpdate, OrderUpdate, PositionUpdate } from "../types";

describe("QuotesTable", () => {
  it("renders a row per instrument and shows the string bid verbatim", () => {
    const quotes: Record<string, QuoteUpdate> = {
      "AAPL.US": { instrument_id: "AAPL.US", bid_px: "100.25", bid_sz: "5", ask_px: "100.27", ask_sz: "8", mid: "", ts_ns: 1 },
    };
    render(<QuotesTable quotes={quotes} />);
    expect(screen.getByText("100.25")).toBeInTheDocument();
    expect(screen.getByText("AAPL.US")).toBeInTheDocument();
    expect(screen.getByText("BTC-USD.X")).toBeInTheDocument(); // present even with no data
  });
});

describe("PositionsTable", () => {
  it("fires onClose for the row's instrument", async () => {
    const positions: Record<string, PositionUpdate> = { "AAPL.US": { instrument_id: "AAPL.US", net_qty: "10" } };
    const onClose = vi.fn();
    render(<PositionsTable positions={positions} onClose={onClose} closing={null} />);
    await userEvent.click(screen.getByRole("button", { name: /close/i }));
    expect(onClose).toHaveBeenCalledWith("AAPL.US");
  });
});

describe("OrdersBlotter", () => {
  it("renders order rows with string money fields", () => {
    const orders: Record<string, OrderUpdate> = {
      o1: { order_id: "o1", instrument_id: "AAPL.US", side: "buy", status: "filled", qty: "10", filled_qty: "10", avg_fill_px: "100.26", ts_ns: 2 },
    };
    render(<OrdersBlotter orders={orders} />);
    expect(screen.getByText("100.26")).toBeInTheDocument();
    expect(screen.getByText("filled")).toBeInTheDocument();
  });
});
