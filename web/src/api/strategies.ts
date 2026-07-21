import { request } from "./client";

export type StrategyStatus = "candidate" | "approved" | "rejected" | "retired";

export interface SpecUniverseJson {
  asset_class?: string;
  symbols?: string[];
  [k: string]: unknown;
}

export interface SpecRiskJson {
  max_positions?: number;
  max_gross_exposure?: number;
  daily_loss_kill_pct?: number;
  max_drawdown_kill_pct?: number;
  venue_deviation_max_bps?: number;
  [k: string]: unknown;
}

export interface SpecSignalJson {
  id?: string;
  type?: string;
  [k: string]: unknown;
}

/**
 * Permissive view of the opaque `spec` JSONB. Every field optional — the UI
 * renders what's present plus the raw JSON, and never throws on an
 * unfamiliar spec shape (v0.1 vs v0.2, or a future spec version).
 */
export interface SpecJson {
  spec_version?: string;
  id?: string;
  name?: string;
  /** Present on v0.2 specs only (internally-tagged `kind`): "signal_based" | "dca". */
  kind?: string;
  universe?: SpecUniverseJson;
  signals?: SpecSignalJson[];
  risk?: SpecRiskJson;
  [k: string]: unknown;
}

export interface StrategyRow {
  id: string;
  version: number;
  spec: SpecJson;
  status: StrategyStatus;
  created_at: string;
}

export interface BacktestSummaryJson {
  sharpe?: string;
  max_drawdown_pct?: string;
  total_return_pct?: string;
  num_trades?: number;
}

/**
 * One gate violation. The wire shape is serde's default EXTERNALLY-TAGGED
 * struct-variant representation: a single-key object keyed by the Rust
 * variant name (e.g. `"StatedNeqRecomputed"`), value the variant's own
 * fields (`metric`, `stated`, `recomputed`, `enforce`, …) — never a flat
 * `{kind, metric, ...}` object. Money/decimal fields inside are strings.
 * Verified directly against `promotion::check::Violation`'s real
 * serialization (see `docs/superpowers/plans/2026-07-20-strategy-factory-ui.md`).
 */
export type ViolationJson = Record<string, Record<string, unknown> | undefined>;

/** The single (and only) key of an externally-tagged `ViolationJson` object. */
export function violationKind(v: ViolationJson): string {
  return Object.keys(v)[0] ?? "violation";
}

/** The variant's own fields — `{}` for a shape with no matching key. */
export function violationDetail(v: ViolationJson): Record<string, unknown> {
  return v[violationKind(v)] ?? {};
}

export interface PromotionReportJson {
  spec_id?: string;
  version?: number | null;
  backtest?: BacktestSummaryJson;
  verdict?: "Pass" | "Fail";
  violations?: ViolationJson[];
  recomputed?: Record<string, unknown>;
  stated?: Record<string, unknown> | null;
  [k: string]: unknown;
}

export interface PromotionRow {
  promotion_id: number;
  id: string;
  version: number;
  report: PromotionReportJson;
  verdict: "Pass" | "Fail";
  created_at: string;
}

export function listStrategies(status: StrategyStatus): Promise<StrategyRow[]> {
  return request<StrategyRow[]>(`/strategies?status=${encodeURIComponent(status)}`);
}

export function getStrategy(id: string): Promise<StrategyRow[]> {
  return request<StrategyRow[]>(`/strategies/${encodeURIComponent(id)}`);
}

export function listPromotions(id: string): Promise<PromotionRow[]> {
  return request<PromotionRow[]>(`/strategies/${encodeURIComponent(id)}/promotions`);
}
