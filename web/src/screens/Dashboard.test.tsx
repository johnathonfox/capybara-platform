import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router-dom";
import { Dashboard } from "./Dashboard";
import { AuthProvider } from "../auth/AuthContext";
import * as authApi from "../api/auth";
import * as ordersApi from "../api/orders";

// The ws hook must not open a real socket in jsdom.
vi.mock("../ws/useMarketData", () => ({
  useMarketData: () => ({ state: { quotes: {}, orders: {}, positions: {} }, status: "open" }),
}));

function renderDash() {
  vi.spyOn(authApi, "me").mockResolvedValue({ username: "admin", role: "admin" });
  vi.spyOn(authApi, "fetchCsrf").mockResolvedValue("TOK");
  return render(
    <AuthProvider>
      <MemoryRouter><Dashboard /></MemoryRouter>
    </AuthProvider>
  );
}

describe("Dashboard", () => {
  beforeEach(() => vi.restoreAllMocks());

  it("shows the panels and submits an order via placeOrder", async () => {
    const place = vi.spyOn(ordersApi, "placeOrder").mockResolvedValue({});
    renderDash();
    await waitFor(() => expect(screen.getByText("Quotes")).toBeInTheDocument());
    await userEvent.type(screen.getByLabelText(/quantity/i), "1");
    await userEvent.click(screen.getByRole("button", { name: /place order/i }));
    await waitFor(() => expect(place).toHaveBeenCalledTimes(1));
    expect(place.mock.calls[0][0]).toMatchObject({ instrument_id: "AAPL.US", qty: "1" });
  });
});
