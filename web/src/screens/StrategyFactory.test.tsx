import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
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
    ];
    vi.spyOn(strategiesApi, "listStrategies").mockResolvedValue(rows);

    renderFactory();

    await waitFor(() => expect(screen.getByText("btc-reversion-v1")).toBeInTheDocument());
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
});
