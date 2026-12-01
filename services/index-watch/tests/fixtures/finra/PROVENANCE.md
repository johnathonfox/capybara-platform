# FINRA fixtures

`CNMSshvol20261130-excerpt.txt`: FINRA's consolidated daily short-sale volume
file for trade date 2026-11-30, fetched from
`https://cdn.finra.org/equity/regsho/daily/CNMSshvol20261130.txt` on the paper
host (paper-run `flows`, 2026-12-01 01:37 UTC; HTTP 200, 550,352 bytes, 12,376
rows). Kept: the header, the rows for AMD, NVDA, SOXL and SOXS, and the
trailer, each line verbatim and in file order. Nothing else is edited.
