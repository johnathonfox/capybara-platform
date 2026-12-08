# nasdaq_halts_2026-12-08.xml

Nasdaq Trader's public trading-halts RSS
(`https://www.nasdaqtrader.com/rss.aspx?feed=tradehalts`), read from the paper
host by the read-only paper-run `scan-data-probe` on 2026-12-08 at 01:03Z and
01:05Z (Monday 2026-12-07, 20:03–20:05 ET). The whole body was 311,553 bytes
and 209 items. This file keeps, unedited apart from transport:

- the channel head as sent (UTF-8 BOM, `ttl` 1, `numItems` 209);
- the first 8 `LUDP` items (LULD pauses) of the 01:03Z read, with their
  `description` tables;
- every item of the 01:05Z read that is not `LUDP` (43: `M`, `T3`, `M1`,
  `H11`, `T12`), with their `description` elements removed by the capture;
- the channel's closing tags.

"Transport": the capture removed CR and LF inside each item to print it as
one log line, and the second read's `description` CDATA (an HTML table
repeating the item's fields). Nothing else was changed; no item was written
by hand (CLAUDE.md: golden fixtures are captured frames).
