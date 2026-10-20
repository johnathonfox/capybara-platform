# Split activity fixture — provenance (F-43)

`alpaca_activities_split_amtd.json` — a REAL
`GET /v2/account/activities?activity_types=SPLIT&after=2000-01-01T00:00:00Z&page_size=100`
response from the Alpaca **paper** account, the page reconcile's split walk
requests. Captured 2026-10-20 14:04Z by paper-run `amtd-split` (read-only; run
39436019399, commit `35b98c9` on `paper-run`, frame `activities_split_all`).
The host printed sha256 `be036eb8be7d15c45805f077304b276d86706a9a4999158fa9aba69ca898439c`
of the body plus one newline, and this file (the body plus one newline)
matches it.

What it holds: AMTD's 1:60 reverse split (ex-date 2026-10-19), as the two legs
Alpaca writes for every split, sharing a `group_id`:

- `REMOVE`: `qty` `-10`, the old CUSIP `00180G304`;
- `ADD`: `qty` `0.166666667`, the new CUSIP `00180G403`.

Both posted at `2026-10-19T17:29:45.063112Z`, after the operator's 10 shares
filled at $25 that morning (13:53Z). The position at the broker afterwards was
`0.166666667` at a `0` cost basis (`position_amtd`, same run). Never hand-edit;
capture a new frame instead.
