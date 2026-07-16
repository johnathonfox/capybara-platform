import React, { useState } from "react";
import { useNavigate, Link as RouterLink } from "react-router-dom";
import { QRCodeSVG } from "qrcode.react";
import { Box, Button, TextField, Typography, Alert, Paper, Link } from "@mui/material";
import { setup, confirmMfa, type SetupResp } from "../api/auth";
import { ApiError } from "../api/client";

function mapSetupError(e: unknown): string {
  if (e instanceof ApiError) {
    if (e.status === 409) return "Already initialized — go to sign in.";
    if (e.status === 429) return "Rate limited — wait a moment and retry.";
  }
  return "Something went wrong. Try again.";
}

export function SetupWizard() {
  const nav = useNavigate();
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [code, setCode] = useState("");
  const [enrolled, setEnrolled] = useState<SetupResp | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function doSetup(e: React.FormEvent) {
    e.preventDefault();
    setError(null); setBusy(true);
    try { setEnrolled(await setup(username, password)); }
    catch (err) { setError(mapSetupError(err)); }
    finally { setBusy(false); }
  }

  async function doConfirm(e: React.FormEvent) {
    e.preventDefault();
    setError(null); setBusy(true);
    try { await confirmMfa(username, password, code); nav("/login"); }
    catch { setError("Invalid code — check your authenticator and retry."); }
    finally { setBusy(false); }
  }

  return (
    <Box sx={{ display: "flex", justifyContent: "center", mt: 8 }}>
      <Paper sx={{ p: 4, width: 400 }}>
        <Typography variant="h5" gutterBottom>Capybara — First-run setup</Typography>
        {error && <Alert severity="warning" sx={{ mb: 2 }}>{error}</Alert>}
        {!enrolled ? (
          <Box component="form" onSubmit={doSetup}>
            <TextField label="Username" fullWidth margin="normal" value={username} onChange={(e) => setUsername(e.target.value)} />
            <TextField label="Password" type="password" fullWidth margin="normal" value={password} onChange={(e) => setPassword(e.target.value)} />
            <Button type="submit" variant="contained" fullWidth sx={{ mt: 2 }} disabled={busy}>Create account</Button>
            <Typography variant="body2" sx={{ mt: 2 }}>
              Already set up? <Link component={RouterLink} to="/login">Sign in</Link>
            </Typography>
          </Box>
        ) : (
          <Box component="form" onSubmit={doConfirm}>
            <Typography variant="body2" gutterBottom>Scan with your authenticator, then enter a code to confirm.</Typography>
            <Box sx={{ display: "flex", justifyContent: "center", my: 2 }}>
              <QRCodeSVG value={enrolled.otpauth_url} size={180} />
            </Box>
            <Typography variant="caption" component="div" sx={{ wordBreak: "break-all", mb: 2 }}>
              Secret: {enrolled.secret_base32}
            </Typography>
            <TextField label="MFA code" fullWidth margin="normal" value={code} onChange={(e) => setCode(e.target.value)} inputProps={{ inputMode: "numeric" }} />
            <Button type="submit" variant="contained" fullWidth sx={{ mt: 2 }} disabled={busy}>Confirm</Button>
          </Box>
        )}
      </Paper>
    </Box>
  );
}
