import { Table, TableBody, TableCell, TableHead, TableRow, Typography } from "@mui/material";
import type { OrderUpdate } from "../types";

export function OrdersBlotter({ orders }: { orders: Record<string, OrderUpdate> }) {
  const rows = Object.values(orders).sort((a, b) => b.ts_ns - a.ts_ns);
  return (
    <>
      <Typography variant="h6" gutterBottom>Orders</Typography>
      <Table size="small">
        <TableHead>
          <TableRow>
            <TableCell>Instrument</TableCell>
            <TableCell>Side</TableCell>
            <TableCell>Status</TableCell>
            <TableCell align="right">Qty</TableCell>
            <TableCell align="right">Filled</TableCell>
            <TableCell align="right">Avg px</TableCell>
          </TableRow>
        </TableHead>
        <TableBody>
          {rows.length === 0 ? (
            <TableRow><TableCell colSpan={6}>No orders yet.</TableCell></TableRow>
          ) : rows.map((o) => (
            <TableRow key={o.order_id}>
              <TableCell>{o.instrument_id}</TableCell>
              <TableCell>{o.side}</TableCell>
              <TableCell>{o.status}</TableCell>
              <TableCell align="right">{o.qty}</TableCell>
              <TableCell align="right">{o.filled_qty}</TableCell>
              <TableCell align="right">{o.avg_fill_px}</TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </>
  );
}
