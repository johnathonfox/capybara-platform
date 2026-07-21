import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter, Routes, Route } from "react-router-dom";
import { StrategyDetail } from "./StrategyDetail";
import * as strategiesApi from "../api/strategies";
import type { StrategyRow, PromotionRow } from "../api/strategies";

function renderDetail(id: string) {
  return render(
    <MemoryRouter initialEntries={[`/factory/${id}`]}>
      <Routes>
        <Route path="/factory/:id" element={<StrategyDetail />} />
      </Routes>
    </MemoryRouter>,
  );
}

describe("StrategyDetail", () => {
  beforeEach(() => vi.restoreAllMocks());

  it("renders the spec summary and a Fail promotion's verdict, violations, and backtest", async () => {
    const versions: StrategyRow[] = [{
      id: "btc-reversion-v1", version: 1, status: "rejected", created_at: "2026-07-18T00:00:00Z",
      spec: {
        spec_version: "0.1", id: "btc-reversion-v1", name: "BTC mean reversion",
        universe: { asset_class: "crypto", symbols: ["BTC-USD.X", "ETH-USD.X"] },
        risk: { max_positions: 2, max_gross_exposure: 0.5, daily_loss_kill_pct: 2, max_drawdown_kill_pct: 8 },
      },
    }];
    const promotions: PromotionRow[] = [{
      promotion_id: 1, id: "btc-reversion-v1", version: 1, verdict: "Fail", created_at: "2026-07-19T00:00:00Z",
      report: {
        spec_id: "btc-reversion-v1", version: 1, verdict: "Fail",
        backtest: { sharpe: "0.10", max_drawdown_pct: "30", total_return_pct: "-2.5", num_trades: 1 },
        violations: [
          { StatedNeqRecomputed: { metric: "RiskReward", stated: "2.5", recomputed: "1.37", enforce: true } },
        ],
      },
    }];
    vi.spyOn(strategiesApi, "getStrategy").mockResolvedValue(versions);
    vi.spyOn(strategiesApi, "listPromotions").mockResolvedValue(promotions);

    renderDetail("btc-reversion-v1");

    await waitFor(() => expect(screen.getByText(/spec_version=0.1/)).toBeInTheDocument());
    expect(screen.getByText(/BTC-USD.X, ETH-USD.X/)).toBeInTheDocument();
    expect(screen.getByText("Fail")).toBeInTheDocument(); // verdict chip
    // Pins that a rejected strategy surfaces WHY: the violation kind + metric
    // (`${kind} — ${metric}`, per ViolationItem's `primary`), not just the kind.
    expect(screen.getByText(/StatedNeqRecomputed\s+—\s+RiskReward/)).toBeInTheDocument();
    // Pins that both the stated and recomputed values render verbatim
    // (`stated=${stated}  recomputed=${recomputed}`, per ViolationItem's `secondary`).
    expect(screen.getByText(/stated=2\.5\s+recomputed=1\.37/)).toBeInTheDocument();
    expect(screen.getByText(/sharpe=0.10/)).toBeInTheDocument();
  });

  it("shows 'no promotion attempts yet' when the promotion list is empty", async () => {
    const versions: StrategyRow[] = [{
      id: "new-strategy", version: 1, status: "candidate", created_at: "2026-07-20T00:00:00Z",
      spec: { spec_version: "0.1", id: "new-strategy" },
    }];
    vi.spyOn(strategiesApi, "getStrategy").mockResolvedValue(versions);
    vi.spyOn(strategiesApi, "listPromotions").mockResolvedValue([]);

    renderDetail("new-strategy");

    await waitFor(() => expect(screen.getByText("No promotion attempts yet.")).toBeInTheDocument());
  });
});
