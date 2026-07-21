import { useState } from "react";
import { Link as RouterLink } from "react-router-dom";
import {
  AppBar, Toolbar, Typography, Button, Container, Grid, Paper, Chip, Snackbar, Alert,
} from "@mui/material";
import { useAuth } from "../auth/AuthContext";
import { useMarketData } from "../ws/useMarketData";
import { QuotesTable } from "../components/QuotesTable";
import { PositionsTable } from "../components/PositionsTable";
import { OrdersBlotter } from "../components/OrdersBlotter";
import { OrderTicket } from "../components/OrderTicket";
import { placeOrder, closePosition, type OrderRequest } from "../api/orders";
import { ApiError } from "../api/client";

function describeError(e: unknown): string {
  if (e instanceof ApiError) return e.code ? `Rejected: ${e.code}` : `Error ${e.status}`;
  return "Request failed.";
}

export function Dashboard() {
  const { user, signOut } = useAuth();
  const { state, status } = useMarketData(true);
  const [busy, setBusy] = useState(false);
  const [closing, setClosing] = useState<string | null>(null);
  const [toast, setToast] = useState<{ severity: "success" | "error"; msg: string } | null>(null);

  async function onPlace(req: OrderRequest) {
    setBusy(true);
    try { await placeOrder(req); setToast({ severity: "success", msg: "Order submitted." }); }
    catch (e) { setToast({ severity: "error", msg: describeError(e) }); }
    finally { setBusy(false); }
  }

  async function onClose(id: string) {
    setClosing(id);
    try { await closePosition(id); setToast({ severity: "success", msg: `Close submitted for ${id}.` }); }
    catch (e) { setToast({ severity: "error", msg: describeError(e) }); }
    finally { setClosing(null); }
  }

  return (
    <>
      <AppBar position="static">
        <Toolbar>
          <Typography variant="h6" sx={{ flexGrow: 1 }}>Capybara</Typography>
          <Chip
            label={status === "open" ? "live" : status === "connecting" ? "connecting…" : "reconnecting…"}
            color={status === "open" ? "success" : "default"}
            size="small"
            sx={{ mr: 2 }}
          />
          <Button color="inherit" component={RouterLink} to="/factory" sx={{ mr: 1 }}>Strategy Factory</Button>
          <Typography variant="body2" sx={{ mr: 2 }}>{user?.username} ({user?.role})</Typography>
          <Button color="inherit" onClick={signOut}>Logout</Button>
        </Toolbar>
      </AppBar>
      <Container maxWidth="lg" sx={{ mt: 3 }}>
        <Grid container spacing={2}>
          <Grid item xs={12} md={7}><Paper sx={{ p: 2 }}><QuotesTable quotes={state.quotes} /></Paper></Grid>
          <Grid item xs={12} md={5}><Paper sx={{ p: 2 }}><OrderTicket onSubmit={onPlace} busy={busy} /></Paper></Grid>
          <Grid item xs={12} md={6}><Paper sx={{ p: 2 }}><PositionsTable positions={state.positions} onClose={onClose} closing={closing} /></Paper></Grid>
          <Grid item xs={12} md={6}><Paper sx={{ p: 2 }}><OrdersBlotter orders={state.orders} /></Paper></Grid>
        </Grid>
      </Container>
      <Snackbar open={!!toast} autoHideDuration={5000} onClose={() => setToast(null)} anchorOrigin={{ vertical: "bottom", horizontal: "center" }}>
        {toast ? <Alert severity={toast.severity} onClose={() => setToast(null)}>{toast.msg}</Alert> : undefined}
      </Snackbar>
    </>
  );
}
