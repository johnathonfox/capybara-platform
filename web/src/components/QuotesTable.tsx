import { Table, TableBody, TableCell, TableHead, TableRow, Typography } from "@mui/material";
import type { QuoteUpdate } from "../types";
import { INSTRUMENTS } from "../constants";

const DASH = "—";

function priceCells(q: QuoteUpdate | undefined) {
  if (!q) return { bid: DASH, ask: DASH, size: DASH };
  if (q.bid_px === "" && q.ask_px === "" && q.mid !== "") {
    return { bid: q.mid, ask: q.mid, size: DASH };
  }
  return { bid: q.bid_px || DASH, ask: q.ask_px || DASH, size: q.bid_sz || DASH };
}

export function QuotesTable({ quotes }: { quotes: Record<string, QuoteUpdate> }) {
  return (
    <>
      <Typography variant="h6" gutterBottom>Quotes</Typography>
      <Table size="small">
        <TableHead>
          <TableRow>
            <TableCell>Instrument</TableCell>
            <TableCell align="right">Bid</TableCell>
            <TableCell align="right">Ask</TableCell>
            <TableCell align="right">Bid size</TableCell>
          </TableRow>
        </TableHead>
        <TableBody>
          {INSTRUMENTS.map((id) => {
            const c = priceCells(quotes[id]);
            return (
              <TableRow key={id}>
                <TableCell>{id}</TableCell>
                <TableCell align="right">{c.bid}</TableCell>
                <TableCell align="right">{c.ask}</TableCell>
                <TableCell align="right">{c.size}</TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
    </>
  );
}
