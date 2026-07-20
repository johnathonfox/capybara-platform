import React, { useState } from "react";
import {
  Box, Button, MenuItem, TextField, Typography, FormControlLabel, Radio, RadioGroup, Checkbox, Stack,
} from "@mui/material";
import type { OrderRequest } from "../api/orders";
import { INSTRUMENTS } from "../constants";

type Sizing = "qty" | "notional";

export function OrderTicket({ onSubmit, busy }: { onSubmit: (req: OrderRequest) => void; busy: boolean }) {
  const [instrument, setInstrument] = useState<string>(INSTRUMENTS[0]);
  const [side, setSide] = useState("buy");
  const [orderType, setOrderType] = useState("market");
  const [sizing, setSizing] = useState<Sizing>("qty");
  const [qty, setQty] = useState("");
  const [notional, setNotional] = useState("");
  const [limitPrice, setLimitPrice] = useState("");
  const [stopPrice, setStopPrice] = useState("");
  const [tif, setTif] = useState("day");
  const [bracket, setBracket] = useState(false);
  const [tpLimit, setTpLimit] = useState("");
  const [slStop, setSlStop] = useState("");
  const [slLimit, setSlLimit] = useState("");

  const needsLimit = orderType === "limit" || orderType === "stop_limit";
  const needsStop = orderType === "stop" || orderType === "stop_limit";

  function submit(e: React.FormEvent) {
    e.preventDefault();
    const req: OrderRequest = {
      instrument_id: instrument, side, order_type: orderType, time_in_force: tif,
    };
    if (sizing === "qty") req.qty = qty; else req.notional = notional;
    if (needsLimit && limitPrice) req.limit_price = limitPrice;
    if (needsStop && stopPrice) req.stop_price = stopPrice;
    if (bracket) {
      req.order_class = "bracket";
      req.take_profit = { limit_price: tpLimit };
      req.stop_loss = slLimit ? { stop_price: slStop, limit_price: slLimit } : { stop_price: slStop };
    }
    onSubmit(req);
  }

  return (
    <Box component="form" onSubmit={submit}>
      <Typography variant="h6" gutterBottom>Order ticket</Typography>
      <TextField select label="Instrument" fullWidth margin="dense" value={instrument} onChange={(e) => setInstrument(e.target.value)}>
        {INSTRUMENTS.map((id) => <MenuItem key={id} value={id}>{id}</MenuItem>)}
      </TextField>
      <TextField select label="Side" fullWidth margin="dense" value={side} onChange={(e) => setSide(e.target.value)}>
        <MenuItem value="buy">buy</MenuItem>
        <MenuItem value="sell">sell</MenuItem>
      </TextField>
      <TextField select label="Type" fullWidth margin="dense" value={orderType} onChange={(e) => setOrderType(e.target.value)}>
        {["market", "limit", "stop", "stop_limit"].map((t) => <MenuItem key={t} value={t}>{t}</MenuItem>)}
      </TextField>

      <RadioGroup row value={sizing} onChange={(e) => setSizing(e.target.value as Sizing)}>
        <FormControlLabel value="qty" control={<Radio />} label="Qty" />
        <FormControlLabel value="notional" control={<Radio />} label="Notional" />
      </RadioGroup>
      {sizing === "qty" ? (
        <TextField label="Quantity" fullWidth margin="dense" value={qty} onChange={(e) => setQty(e.target.value)} inputProps={{ inputMode: "decimal" }} />
      ) : (
        <TextField label="Amount" fullWidth margin="dense" value={notional} onChange={(e) => setNotional(e.target.value)} inputProps={{ inputMode: "decimal" }} />
      )}

      {needsLimit && <TextField label="Limit price" fullWidth margin="dense" value={limitPrice} onChange={(e) => setLimitPrice(e.target.value)} inputProps={{ inputMode: "decimal" }} />}
      {needsStop && <TextField label="Stop price" fullWidth margin="dense" value={stopPrice} onChange={(e) => setStopPrice(e.target.value)} inputProps={{ inputMode: "decimal" }} />}

      <TextField select label="Time in force" fullWidth margin="dense" value={tif} onChange={(e) => setTif(e.target.value)}>
        <MenuItem value="day">day</MenuItem>
        <MenuItem value="gtc">gtc</MenuItem>
      </TextField>

      <FormControlLabel control={<Checkbox checked={bracket} onChange={(e) => setBracket(e.target.checked)} />} label="Bracket (take-profit + stop-loss)" />
      {bracket && (
        <Stack spacing={1}>
          <TextField label="Take-profit limit" fullWidth margin="dense" value={tpLimit} onChange={(e) => setTpLimit(e.target.value)} inputProps={{ inputMode: "decimal" }} />
          <TextField label="Stop-loss stop" fullWidth margin="dense" value={slStop} onChange={(e) => setSlStop(e.target.value)} inputProps={{ inputMode: "decimal" }} />
          <TextField label="Stop-loss limit (optional)" fullWidth margin="dense" value={slLimit} onChange={(e) => setSlLimit(e.target.value)} inputProps={{ inputMode: "decimal" }} />
        </Stack>
      )}

      <Button type="submit" variant="contained" fullWidth sx={{ mt: 2 }} disabled={busy}>Place order</Button>
    </Box>
  );
}
