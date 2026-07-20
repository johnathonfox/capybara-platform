import { Table, TableBody, TableCell, TableHead, TableRow, Button, Typography } from "@mui/material";
import type { PositionUpdate } from "../types";

export function PositionsTable({
  positions, onClose, closing,
}: {
  positions: Record<string, PositionUpdate>;
  onClose: (id: string) => void;
  closing: string | null;
}) {
  const rows = Object.values(positions).filter((p) => p.net_qty !== "0" && p.net_qty !== "");
  return (
    <>
      <Typography variant="h6" gutterBottom>Positions</Typography>
      <Table size="small">
        <TableHead>
          <TableRow>
            <TableCell>Instrument</TableCell>
            <TableCell align="right">Net qty</TableCell>
            <TableCell align="right">Action</TableCell>
          </TableRow>
        </TableHead>
        <TableBody>
          {rows.length === 0 ? (
            <TableRow><TableCell colSpan={3}>No open positions.</TableCell></TableRow>
          ) : rows.map((p) => (
            <TableRow key={p.instrument_id}>
              <TableCell>{p.instrument_id}</TableCell>
              <TableCell align="right">{p.net_qty}</TableCell>
              <TableCell align="right">
                <Button size="small" color="warning" disabled={closing === p.instrument_id} onClick={() => onClose(p.instrument_id)}>
                  {closing === p.instrument_id ? "Closing…" : "Close"}
                </Button>
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </>
  );
}
