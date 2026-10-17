-- Followed equities (DECISIONS 23, issue #256): `SYM.US` ids outside the
-- instrument registry that the platform streams, stores and measures like
-- registry equities, so a brief and (from #261) a bot may use them.
--
-- core-api owns the set: an admin follows by hand, and a brief on a stock
-- outside the registry follows it (#258). Following checks the broker's
-- listing (active, tradable, us_equity) and a cap, both in core-api; this
-- table only holds the result. Identity stays decision 20's pure rule, so
-- `instrument_id` is always `<alpaca symbol>.US`, never a registry id and
-- never crypto.
--
-- `history_state` is written by the history loader (#257): `none` until it
-- starts, `loading` while it backfills, `loaded` once the bars are stored.
CREATE TABLE IF NOT EXISTS followed_equities (
    instrument_id TEXT        PRIMARY KEY CHECK (instrument_id ~ '^[A-Z][A-Z.]*[A-Z]\.US$'
                                                 OR instrument_id ~ '^[A-Z]\.US$'),
    followed_by   TEXT        NOT NULL,
    reason        TEXT        NOT NULL CHECK (reason IN ('brief', 'operator')),
    followed_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    history_state TEXT        NOT NULL DEFAULT 'none'
                              CHECK (history_state IN ('none', 'loading', 'loaded'))
);
