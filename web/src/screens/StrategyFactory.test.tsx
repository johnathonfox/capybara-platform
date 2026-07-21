import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { MemoryRouter } from "react-router-dom";
import { StrategyFactory } from "./StrategyFactory";
import * as strategiesApi from "../api/strategies";
import type { StrategyRow } from "../api/strategies";

function renderFactory() {
  return render(<MemoryRouter><StrategyFactory /></MemoryRouter>);
}

describe("StrategyFactory", () => {
  beforeEach(() => vi.restoreAllMocks());

  it("renders a table row per strategy at the selected status, linking to /factory/:id", async () => {
    const rows: StrategyRow[] = [
      { id: "btc-reversion-v1", version: 2, spec: { spec_version: "0.1" }, status: "approved", created_at: "2026-07-18T00:00:00Z" },
      { id: "eth-momentum-v3", version: 1, spec: { spec_version: "0.1" }, status: "approved", created_at: "2026-07-19T00:00:00Z" },
    ];
    vi.spyOn(strategiesApi, "listStrategies").mockResolvedValue(rows);

    renderFactory();

    await waitFor(() => expect(screen.getByText("btc-reversion-v1")).toBeInTheDocument());
    expect(screen.getByText("eth-momentum-v3")).toBeInTheDocument();
    expect(screen.getByRole("link", { name: "btc-reversion-v1" })).toHaveAttribute(
      "href", "/factory/btc-reversion-v1",
    );
    expect(strategiesApi.listStrategies).toHaveBeenCalledWith("approved");
  });

  it("shows the empty-state row when no strategies match the status", async () => {
    vi.spyOn(strategiesApi, "listStrategies").mockResolvedValue([]);

    renderFactory();

    await waitFor(() => expect(screen.getByText("No strategies at this status.")).toBeInTheDocument());
  });

  it("refetches by status and swaps rows when the Rejected tab is clicked", async () => {
    const approvedRow: StrategyRow = {
      id: "btc-reversion-v1", version: 2, spec: { spec_version: "0.1" }, status: "approved", created_at: "2026-07-18T00:00:00Z",
    };
    const rejectedRow: StrategyRow = {
      id: "eth-scalper-v1", version: 1, spec: { spec_version: "0.1" }, status: "rejected", created_at: "2026-07-19T00:00:00Z",
    };
    vi.spyOn(strategiesApi, "listStrategies").mockImplementation((s) =>
      Promise.resolve(s === "rejected" ? [rejectedRow] : [approvedRow]),
    );

    renderFactory();

    await waitFor(() => expect(screen.getByText("btc-reversion-v1")).toBeInTheDocument());

    await userEvent.click(screen.getByRole("tab", { name: "Rejected" }));

    await waitFor(() => expect(screen.getByText("eth-scalper-v1")).toBeInTheDocument());
    expect(screen.queryByText("btc-reversion-v1")).not.toBeInTheDocument();
    expect(strategiesApi.listStrategies).toHaveBeenCalledWith("rejected");
  });
});
