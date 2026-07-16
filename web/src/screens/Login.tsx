import React, { useState } from "react";
import { useNavigate, Link as RouterLink } from "react-router-dom";
import { Box, Button, TextField, Typography, Alert, Paper, Link } from "@mui/material";
import { login } from "../api/auth";
import { ApiError } from "../api/client";
import { useAuth } from "../auth/AuthContext";

function mapError(e: unknown): string {
  if (e instanceof ApiError) {
    if (e.status === 403) return "Complete MFA enrollment first.";
    if (e.status === 401) return "Invalid credentials or code.";
    if (e.status === 429) return "Rate limited — wait a moment and retry.";
  }
  return "Something went wrong. Try again.";
}

export function Login() {
  const nav = useNavigate();
  const { setUser } = useAuth();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [code, setCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    setError(null);
    setBusy(true);
    try {
      const r = await login({ username, password, code });
      setUser({ username: r.username, role: r.role });
      nav("/");
    } catch (err) {
      setError(mapError(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Box sx={{ display: "flex", justifyContent: "center", mt: 8 }}>
      <Paper sx={{ p: 4, width: 360 }} component="form" onSubmit={submit}>
        <Typography variant="h5" gutterBottom>Capybara — Sign in</Typography>
        {error && <Alert severity="error" sx={{ mb: 2 }}>{error}</Alert>}
        <TextField label="Username" fullWidth margin="normal" value={username} onChange={(e) => setUsername(e.target.value)} />
        <TextField label="Password" type="password" fullWidth margin="normal" value={password} onChange={(e) => setPassword(e.target.value)} />
        <TextField label="MFA code" fullWidth margin="normal" value={code} onChange={(e) => setCode(e.target.value)} inputProps={{ inputMode: "numeric" }} />
        <Button type="submit" variant="contained" fullWidth sx={{ mt: 2 }} disabled={busy}>Sign in</Button>
        <Typography variant="body2" sx={{ mt: 2 }}>
          First run? <Link component={RouterLink} to="/setup">Set up an account</Link>
        </Typography>
      </Paper>
    </Box>
  );
}
