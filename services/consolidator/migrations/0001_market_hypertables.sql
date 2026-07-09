-- Market-data hypertables. Money is NUMERIC (never float); the partition column
-- is a timestamptz derived from event-ns; raw *_ns kept as bigint for exactness;
-- source is the proto enum's smallint; seq is NUMERIC(20,0), lossless for uint64.
-- TimescaleDB requires any unique index to include the partition column.
CREATE EXTENSION IF NOT EXISTS timescaledb;

-- md.trades.v1 -> md_trades
CREATE TABLE md_trades (
    ts_event      timestamptz   NOT NULL,
    instrument_id text          NOT NULL,
    source        smallint      NOT NULL,
    ts_event_ns   bigint        NOT NULL,
    ts_recv_ns    bigint        NOT NULL,
    price         numeric       NOT NULL,
    size          numeric       NOT NULL,
    seq           numeric(20,0) NOT NULL,
    UNIQUE (ts_event, instrument_id, source, seq)
);
SELECT create_hypertable('md_trades', by_range('ts_event', INTERVAL '1 day'));
ALTER TABLE md_trades SET (timescaledb.compress, timescaledb.compress_segmentby = 'instrument_id');
SELECT add_compression_policy('md_trades', INTERVAL '7 days');

-- md.quotes.v1 -> md_quotes
CREATE TABLE md_quotes (
    ts_event      timestamptz   NOT NULL,
    instrument_id text          NOT NULL,
    source        smallint      NOT NULL,
    ts_event_ns   bigint        NOT NULL,
    ts_recv_ns    bigint        NOT NULL,
    bid_px        numeric       NOT NULL,
    bid_sz        numeric       NOT NULL,
    ask_px        numeric       NOT NULL,
    ask_sz        numeric       NOT NULL,
    seq           numeric(20,0) NOT NULL,
    UNIQUE (ts_event, instrument_id, source, seq)
);
SELECT create_hypertable('md_quotes', by_range('ts_event', INTERVAL '1 day'));
ALTER TABLE md_quotes SET (timescaledb.compress, timescaledb.compress_segmentby = 'instrument_id');
SELECT add_compression_policy('md_quotes', INTERVAL '7 days');

-- md.bars.1m.v1 -> md_bars_1m
CREATE TABLE md_bars_1m (
    ts_open       timestamptz   NOT NULL,
    instrument_id text          NOT NULL,
    span          text          NOT NULL,
    source        smallint      NOT NULL,
    ts_open_ns    bigint        NOT NULL,
    open          numeric       NOT NULL,
    high          numeric       NOT NULL,
    low           numeric       NOT NULL,
    close         numeric       NOT NULL,
    volume        numeric       NOT NULL,
    trade_count   bigint        NOT NULL,
    UNIQUE (ts_open, instrument_id, span, source)
);
SELECT create_hypertable('md_bars_1m', by_range('ts_open', INTERVAL '7 days'));
ALTER TABLE md_bars_1m SET (timescaledb.compress, timescaledb.compress_segmentby = 'instrument_id');
SELECT add_compression_policy('md_bars_1m', INTERVAL '7 days');

-- md.crypto_mid.v1 -> md_crypto_mid
CREATE TABLE md_crypto_mid (
    ts                  timestamptz NOT NULL,
    instrument_id       text        NOT NULL,
    ts_ns               bigint      NOT NULL,
    mid                 numeric     NOT NULL,
    venue_deviation_bps numeric     NOT NULL,
    venue_count         integer     NOT NULL,
    UNIQUE (ts, instrument_id)
);
SELECT create_hypertable('md_crypto_mid', by_range('ts', INTERVAL '7 days'));
ALTER TABLE md_crypto_mid SET (timescaledb.compress, timescaledb.compress_segmentby = 'instrument_id');
SELECT add_compression_policy('md_crypto_mid', INTERVAL '7 days');
