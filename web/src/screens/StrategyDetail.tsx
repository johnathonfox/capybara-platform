import { useEffect, useState } from "react";
import { useParams, Link as RouterLink } from "react-router-dom";
import {
  AppBar, Toolbar, Typography, Container, Paper, Chip, CircularProgress, Alert, Box, Link,
  Divider, List, ListItem, ListItemText,
} from "@mui/material";
import {
  getStrategy, listPromotions, violationKind, violationDetail,
  type StrategyRow, type PromotionRow, type ViolationJson,
} from "../api/strategies";
import { ApiError } from "../api/client";

function describeError(e: unknown): string {
  if (e instanceof ApiError) return e.code ? `Failed: ${e.code}` : `Error ${e.status}`;
  return "Failed to load strategy.";
}

function asString(v: unknown): string | undefined {
  return typeof v === "string" ? v : undefined;
}

function ViolationItem({ v }: { v: ViolationJson }) {
  const kind = violationKind(v);
  const detail = violationDetail(v);
  const metric = asString(detail.metric);
  const stated = asString(detail.stated);
  const recomputed = detail.recomputed === null ? "none" : asString(detail.recomputed);
  const hasComparison = stated !== undefined || recomputed !== undefined;
  return (
    <ListItem disableGutters>
      <ListItemText
        primary={metric ? `${kind} — ${metric}` : kind}
        secondary={hasComparison ? `stated=${stated ?? "—"}  recomputed=${recomputed ?? "—"}` : undefined}
      />
    </ListItem>
  );
}

function PromotionEntry({ p }: { p: PromotionRow }) {
  const bt = p.report.backtest;
  const violations = p.report.violations ?? [];
  return (
    <Box sx={{ mb: 2 }}>
      <Box sx={{ display: "flex", alignItems: "center", gap: 1, mb: 1 }}>
        <Chip size="small" label={p.verdict} color={p.verdict === "Pass" ? "success" : "error"} />
        <Typography variant="body2" color="text.secondary">{p.created_at}</Typography>
      </Box>
      {bt && (
        <Typography variant="body2">
          sharpe={bt.sharpe ?? "—"} · max_drawdown_pct={bt.max_drawdown_pct ?? "—"} ·{" "}
          total_return_pct={bt.total_return_pct ?? "—"} · num_trades={bt.num_trades ?? "—"}
        </Typography>
      )}
      {violations.length > 0 && (
        <List dense disablePadding>
          {violations.map((v, i) => <ViolationItem key={i} v={v} />)}
        </List>
      )}
    </Box>
  );
}

export function StrategyDetail() {
  const { id = "" } = useParams<{ id: string }>();
  const [versions, setVersions] = useState<StrategyRow[]>([]);
  const [promotions, setPromotions] = useState<PromotionRow[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError(null);
    Promise.all([getStrategy(id), listPromotions(id)])
      .then(([v, p]) => { if (active) { setVersions(v); setPromotions(p); } })
      .catch((e) => { if (active) setError(describeError(e)); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [id]);

  const latest = versions[0];
  const spec = latest?.spec;

  return (
    <>
      <AppBar position="static">
        <Toolbar>
          <Typography variant="h6" sx={{ flexGrow: 1 }}>{id}</Typography>
          {latest && <Chip size="small" label={latest.status} sx={{ mr: 2 }} />}
          <Link component={RouterLink} to="/factory" color="inherit" underline="hover" sx={{ mr: 2 }}>
            ← Strategy Factory
          </Link>
          <Link component={RouterLink} to="/" color="inherit" underline="hover">Dashboard</Link>
        </Toolbar>
      </AppBar>
      <Container maxWidth="lg" sx={{ mt: 3 }}>
        {loading ? (
          <Box sx={{ display: "flex", justifyContent: "center", py: 4 }}><CircularProgress /></Box>
        ) : error ? (
          <Alert severity="error">{error}</Alert>
        ) : (
          <>
            <Paper sx={{ p: 2, mb: 2 }}>
              <Typography variant="h6" gutterBottom>Spec</Typography>
              {spec ? (
                <>
                  <Typography variant="body2">
                    spec_version={spec.spec_version ?? "—"}
                    {spec.kind ? ` · kind=${spec.kind}` : ""}
                    {spec.name ? ` · ${spec.name}` : ""}
                  </Typography>
                  {spec.universe && (
                    <Typography variant="body2">
                      universe: {spec.universe.asset_class ?? "—"} — {(spec.universe.symbols ?? []).join(", ")}
                    </Typography>
                  )}
                  {spec.risk && (
                    <Typography variant="body2">
                      risk: max_positions={spec.risk.max_positions ?? "—"} max_gross_exposure=
                      {spec.risk.max_gross_exposure ?? "—"} daily_loss_kill_pct=
                      {spec.risk.daily_loss_kill_pct ?? "—"} max_drawdown_kill_pct=
                      {spec.risk.max_drawdown_kill_pct ?? "—"}
                    </Typography>
                  )}
                  <details>
                    <summary>Raw spec JSON</summary>
                    <pre>{JSON.stringify(spec, null, 2)}</pre>
                  </details>
                </>
              ) : (
                <Typography variant="body2">No versions found.</Typography>
              )}
            </Paper>
            <Paper sx={{ p: 2 }}>
              <Typography variant="h6" gutterBottom>Promotion history</Typography>
              {promotions.length === 0 ? (
                <Typography variant="body2">No promotion attempts yet.</Typography>
              ) : (
                promotions.map((p, i) => (
                  <Box key={p.promotion_id}>
                    <PromotionEntry p={p} />
                    {i < promotions.length - 1 && <Divider sx={{ mb: 2 }} />}
                  </Box>
                ))
              )}
            </Paper>
          </>
        )}
      </Container>
    </>
  );
}
