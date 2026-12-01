# The watch's flows, the Telegram bot, and its read-only token (2026-12-01)

Read-only verification on the paper host after PRs #331-#336 deployed
(paper-run `verify-batch`, 2026-12-01 ~05:50 UTC, and the deploy logs). No
order, position or setting was touched.

## W2: the bot armed

- Deploy of #333 (run 46564980150): `TELEGRAM_BOT_TOKEN` and
  `TELEGRAM_OPERATOR_USER_ID` written from the `capybara-paper` environment;
  the bot rolled out and accepted its token (`capybara_watch_jf_bot`). The
  operator received "telegram-bot up" on the phone at 19:08 PT.
- It was sent twice: the deploy rolled the bot for the flag change, then the
  credentials step restarted it 10 s later. Only when both change in one
  deploy; not fixed.
- Its first alerts were UNKNOWN on both LLM workers' provider checks: a
  failed poll during the deploy had overwritten the last run's verdict.
  Fixed in #334.

## Read-only token (#335, DECISIONS 25 amendment)

- Deploy run 46579176837: `TELEGRAM_READ_TOKEN: generated`, then core-api
  and telegram-bot restarted.
- Since, the bot has logged no warning or error, so its reads succeed with
  the read token; core-api logged no "read-only token refused".
- That a write with it is refused is proven by the integration test
  (`the_read_only_token_reads_but_cannot_place_an_order`: 200 on GET, 403
  on POST, PUT, PATCH, DELETE), not on the host: the paper-run pod does not
  hold the bot's token.

## W4: graded on the composite

| Rec | Issued (UTC) | Source | Action | 1h composite | Close composite |
|---|---|---|---|---|---|
| 2 | 11-30 18:44 | rules | no_new_entries | −0.28% (hit) | −0.87% (hit) |
| 3 | 11-30 19:48 | sweep (v1, left out of the record) | no_new_entries | +0.03% (miss) | −0.43% (hit) |
| 1 | 11-30 17:07 | rules | wait | none (issued before composite grading) | none |

## W7: recommendations to the phone (#336)

`GET /watch/recommendations?after_id=` answers 200. No recommendation has
been issued since the deploy (the stance has held at `no_new_entries`), so
none has reached the phone yet; W7 stays open until one does.

## Flows and the sweep (#331, #332)

`/watch/flows` carries the funds' lines and "INDEX STOCKS"; the latest sweep
finished. Earlier the same night: 14 sessions of FINRA files backfilled, 31
rows each, and SOXS on the board as `inverse` (paper-run `flows`).
