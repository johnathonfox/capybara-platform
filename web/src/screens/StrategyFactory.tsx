import { useEffect, useState } from "react";
import { Link as RouterLink } from "react-router-dom";
import {
  AppBar, Toolbar, Typography, Container, Paper, Tabs, Tab, Table, TableBody,
  TableCell, TableHead, TableRow, Chip, CircularProgress, Alert, Box, Link,
} from "@mui/material";
import { listStrategies, type StrategyRow, type StrategyStatus } from "../api/strategies";
import { ApiError } from "../api/client";

const STATUSES: StrategyStatus[] = ["candidate", "approved", "rejected", "retired"];
const STATUS_LABELS: Record<StrategyStatus, string> = {
  candidate: "Candidate", approved: "Approved", rejected: "Rejected", retired: "Retired",
};

function describeError(e: unknown): string {
  if (e instanceof ApiError) return e.code ? `Failed: ${e.code}` : `Error ${e.status}`;
  return "Failed to load strategies.";
}

export function StrategyFactory() {
  const [status, setStatus] = useState<StrategyStatus>("approved");
  const [rows, setRows] = useState<StrategyRow[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    setLoading(true);
    setError(null);
    listStrategies(status)
      .then((r) => { if (active) setRows(r); })
      .catch((e) => { if (active) setError(describeError(e)); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [status]);

  return (
    <>
      <AppBar position="static">
        <Toolbar>
          <Typography variant="h6" sx={{ flexGrow: 1 }}>Strategy Factory</Typography>
          <Link component={RouterLink} to="/" color="inherit" underline="hover">← Dashboard</Link>
        </Toolbar>
      </AppBar>
      <Container maxWidth="lg" sx={{ mt: 3 }}>
        <Paper sx={{ p: 2 }}>
          <Tabs
            value={status}
            onChange={(_, v: StrategyStatus) => setStatus(v)}
            aria-label="strategy status filter"
            sx={{ mb: 2 }}
          >
            {STATUSES.map((s) => <Tab key={s} value={s} label={STATUS_LABELS[s]} />)}
          </Tabs>
          {loading ? (
            <Box sx={{ display: "flex", justifyContent: "center", py: 4 }}><CircularProgress /></Box>
          ) : error ? (
            <Alert severity="error">{error}</Alert>
          ) : (
            <Table size="small">
              <TableHead>
                <TableRow>
                  <TableCell>ID</TableCell>
                  <TableCell align="right">Version</TableCell>
                  <TableCell>Status</TableCell>
                  <TableCell>Created</TableCell>
                </TableRow>
              </TableHead>
              <TableBody>
                {rows.length === 0 ? (
                  <TableRow><TableCell colSpan={4}>No strategies at this status.</TableCell></TableRow>
                ) : rows.map((r) => (
                  <TableRow key={`${r.id}:${r.version}`} hover>
                    <TableCell>
                      <Link component={RouterLink} to={`/factory/${encodeURIComponent(r.id)}`}>{r.id}</Link>
                    </TableCell>
                    <TableCell align="right">{r.version}</TableCell>
                    <TableCell><Chip size="small" label={r.status} /></TableCell>
                    <TableCell>{r.created_at}</TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          )}
        </Paper>
      </Container>
    </>
  );
}
