//! The swing funnel, `swing_v1` (F-44 D,
//! `docs/superpowers/specs/2026-10-23-f44d-scout-swing-funnel-design.md`),
//! selected by `IDEA_SCAN_FUNNEL=swing`. The movers funnel (`scan.rs`) is
//! untouched and stays the default.
//!
//! Stage 1 keeps liquid shares from the whole market's bars, the broker's
//! asset list and the universe facts; stage 2 reads each shortlisted
//! symbol's daily bars and the market's corporate actions, and admits a
//! symbol only with a named setup that meets the manager's and the gate's
//! own limits. Deterministic end to end; no model picks anything.

pub mod indicators;
pub mod names;
pub mod score;
pub mod setups;
pub mod stage1;
pub mod stage2;

#[cfg(test)]
mod flow_tests;

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde_json::{json, Map, Value};

use context_sources::{
    AssetListSource, CorporateActionsSource, DailyBar, EarningsSource, GroupedDailySource,
    MultiDailyBarSource, NewsSource, QuoteFacts, SnapshotSource,
};
use contracts::idea::Direction;
use contracts::idea_ops::{degraded, drop_reason, funnel};

use crate::config::{ScanConfig, SwingHint};
use crate::context::next_earnings;
use crate::core_api::{CandidateOut, CandidatesReq};
use crate::facts::{UniverseFacts, UniverseFactsSource};
use crate::filters;
use crate::scan::{self, r6, ScanError};
use crate::screener;
use crate::universe::Drops;

use names::{SetupFamily, SetupName};
use setups::{Admitted, Choice, Limits, Structure};
use stage1::Stage1Row;
use stage2::{BarFacts, CorporateActionIndex};

/// What `rank_facts.note` says of every swing candidate's numbers.
const NOTE: &str =
    "a deterministic sort key, not a forecast; every level is a reference the gate recomputes";

/// The swing scan: the latest session at or before `as_of`, through both
/// stages and the walk, to at most `cfg.top_n` candidates. See
/// [`run_with_ledger`], which this wraps; the posted `dropped` counts are
/// its ledger's.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    as_of: NaiveDate,
    now: DateTime<Utc>,
    held: &HashSet<String>,
    grouped: &impl GroupedDailySource,
    assets: &impl AssetListSource,
    facts: &impl UniverseFactsSource,
    bars: &impl MultiDailyBarSource,
    actions: &impl CorporateActionsSource,
    snaps: &impl SnapshotSource,
    earnings: &impl EarningsSource,
    news: &impl NewsSource,
    cfg: &ScanConfig,
) -> Result<CandidatesReq, ScanError> {
    run_with_ledger(
        as_of, now, held, grouped, assets, facts, bars, actions, snaps, earnings, news, cfg,
    )
    .await
    .map(|(req, _)| req)
}

/// A shortlisted symbol with an admitted setup, before the walk.
struct Pick<'a> {
    row: Stage1Row,
    bars: &'a [DailyBar],
    bar_facts: BarFacts,
    structure: Structure,
    best: Admitted,
    score: Decimal,
    matched: Vec<SetupName>,
}

/// Which of the fail-open sources answered this scan.
#[derive(Debug, Clone, Copy)]
struct Answered {
    asset_list: bool,
    universe_facts: bool,
    corporate_actions: bool,
}

/// [`run`], and the drops ledger behind its counts: which symbol dropped
/// for which reason, in the order the funnel met it (slice 3's dry run
/// explains a symbol from it). The request's `dropped` equals the ledger's
/// counts.
///
/// In order (the design's):
/// 1. the session (`scan.rs`'s walk) and the one before, from the grouped
///    bars; no session is [`ScanError::NoSession`];
/// 2. stage 1: [`stage1::bar_rules`]; ONE asset-list call and
///    [`stage1::broker_rule`] (the list down:
///    `degraded::asset_list_unavailable`, no tradability drop, and no short
///    admitted); ONE universe-facts read for the survivors and
///    [`stage1::facts_rules`] (Redis down, or the hash missing so that no
///    survivor has a field: `degraded::universe_facts_unavailable`, facts
///    null, `exclusions_checked.universe_facts` false); [`stage1::shortlist`];
/// 3. ONE multi-symbol bars call for the shortlist and the benchmark,
///    `cfg.bars_lookback` bars to the session. Its failure is
///    [`ScanError::Source`] (the scan retries next tick), never a
///    zero-candidate post; a symbol absent from the answer, or whose bars do
///    not end on the session, drops as `bars_unavailable`; the benchmark
///    absent (or too short for a 20-session return) is
///    `degraded::benchmark_unavailable` once, and every relative-strength
///    term is a neutral 0.5;
/// 4. ONE corporate-actions call over [`stage2::ca_query_window`] (down:
///    `degraded::corporate_actions_unavailable`, the rule skipped);
/// 5. per shortlisted symbol, in shortlist order: [`stage2::bar_rules`],
///    [`stage2::corporate_action_rule`], then [`setups::choose`] over the
///    armed setups (`IDEA_SWING_SETUPS`) scored by [`score::score`]; every
///    drop is recorded with its symbol;
/// 6. the admitted symbols by score, descending, then session dollar
///    volume, descending, then symbol;
/// 7. the walk to `cfg.top_n`: one earnings-calendar call and one snapshots
///    call for the first `top_n x 3` (each fails open with its marker, as in
///    the movers funnel), then per symbol the family quota
///    (`setup_quota_full`, no vendor call), the spread (applied only to a
///    quote stamped inside regular hours), the earnings blackout and news.
///    The quota and the walk's drops can carry it past that window: a
///    symbol in no snapshots call so far asks for the next window, up to
///    `top_n x 3` picks from it on whose family is not yet full, and its
///    quotes join the rest. A failed snapshots call records
///    `degraded::snapshots_unavailable` once and no further call is made;
///    a symbol with no quote is not spread-checked.
#[allow(clippy::too_many_arguments)]
pub async fn run_with_ledger(
    as_of: NaiveDate,
    now: DateTime<Utc>,
    held: &HashSet<String>,
    grouped: &impl GroupedDailySource,
    assets: &impl AssetListSource,
    facts: &impl UniverseFactsSource,
    bars: &impl MultiDailyBarSource,
    actions: &impl CorporateActionsSource,
    snaps: &impl SnapshotSource,
    earnings: &impl EarningsSource,
    news: &impl NewsSource,
    cfg: &ScanConfig,
) -> Result<(CandidatesReq, Drops), ScanError> {
    let swing = &cfg.swing;
    let mut drops = Drops::new();
    let (session, today) = scan::latest_session(grouped, as_of).await?;
    let prev = scan::previous_session(grouped, session).await?;

    // Stage 1.
    let rows = stage1::bar_rules(&today, &prev, held, swing, &mut drops);
    let asset_list = match assets.assets().await {
        // An empty list is not an answer: the broker lists thousands of
        // active US equities, so none at all means the read went wrong, and
        // taking it would drop the whole market as not tradable with no
        // marker. It counts as down, like the facts hash gone missing.
        Ok(list) if list.is_empty() => {
            tracing::warn!(
                "asset list came back empty; no tradability check and no short this scan"
            );
            drops.record_degraded(degraded::ASSET_LIST_UNAVAILABLE);
            None
        }
        Ok(list) => Some(list),
        Err(e) => {
            tracing::warn!(error = %e, "asset list unavailable; no tradability check and no short this scan");
            drops.record_degraded(degraded::ASSET_LIST_UNAVAILABLE);
            None
        }
    };
    let rows = stage1::broker_rule(rows, asset_list.as_deref(), &mut drops);
    let survivors: Vec<String> = rows.iter().map(|r| r.symbol.clone()).collect();
    let universe_facts = match facts.universe_facts(&survivors).await {
        Ok(f) => Some(f),
        Err(e) => {
            tracing::warn!(error = %e, "universe facts unavailable; facts rules skipped");
            drops.record_degraded(degraded::UNIVERSE_FACTS_UNAVAILABLE);
            None
        }
    };
    let rows = stage1::facts_rules(rows, universe_facts.as_ref(), swing, &mut drops);
    let shortlist = stage1::shortlist(rows, swing, &mut drops);

    // Stage 2's bars: the shortlist and the benchmark in one call. A failed
    // call fails the scan, so it is retried rather than posted empty.
    let mut asked: Vec<String> = shortlist.iter().map(|r| r.symbol.clone()).collect();
    if !asked.contains(&swing.benchmark) {
        asked.push(swing.benchmark.clone());
    }
    let all_bars = bars
        .daily_bars_many(&asked, cfg.bars_lookback, session)
        .await?;
    let benchmark_ret20 = all_bars
        .get(&swing.benchmark)
        .and_then(|b| indicators::ret_pct(b, setups::RET_SHORT_BARS));
    if benchmark_ret20.is_none() {
        tracing::warn!(benchmark = %swing.benchmark, "benchmark bars unavailable; relative strength is neutral");
        drops.record_degraded(degraded::BENCHMARK_UNAVAILABLE);
    }

    let (from, to) = stage2::ca_query_window(session, swing);
    let ca_index = match actions.corporate_actions(from, to).await {
        Ok(list) => Some(CorporateActionIndex::new(&list)),
        Err(e) => {
            tracing::warn!(error = %e, "corporate actions unavailable; the rule is skipped");
            drops.record_degraded(degraded::CORPORATE_ACTIONS_UNAVAILABLE);
            None
        }
    };
    let answered = Answered {
        asset_list: asset_list.is_some(),
        universe_facts: universe_facts.is_some(),
        corporate_actions: ca_index.is_some(),
    };

    // Stage 2, symbol by symbol, in shortlist order.
    let limits = Limits {
        level_max_dist_pct: swing.level_max_dist_pct,
        min_geometry_rr: swing.min_geometry_rr,
        min_stop_atr: swing.min_stop_atr,
    };
    let mut picks: Vec<Pick> = Vec::new();
    for row in shortlist {
        let Some(symbol_bars) = all_bars.get(&row.symbol) else {
            drops.record_drop(&row.symbol, drop_reason::BARS_UNAVAILABLE);
            continue;
        };
        // Admission is measured on the session's own close: the close
        // stage 1 recorded (`row.close`, the candidate's posted price) must
        // be the last close the bar rules and the setups read. Bars that end
        // earlier (a symbol halted on the session, a vendor late with its
        // newest bar) would judge the setup, its level distance, reward to
        // risk and stop from an older close while the candidate posts the
        // session's, so they count as no bars.
        if symbol_bars.last().map(|b| b.session) != Some(session) {
            drops.record_drop(&row.symbol, drop_reason::BARS_UNAVAILABLE);
            continue;
        }
        let bar_facts = match stage2::bar_rules(symbol_bars, swing) {
            Ok(f) => f,
            Err(reason) => {
                drops.record_drop(&row.symbol, reason);
                continue;
            }
        };
        if let Some(index) = &ca_index {
            if let Err(reason) =
                stage2::corporate_action_rule(index.for_symbol(&row.symbol), session, swing)
            {
                drops.record_drop(&row.symbol, reason);
                continue;
            }
        }
        let s = setups::structure(symbol_bars);
        let shortable = row.broker.and_then(|b| b.shortable);
        let choice = setups::choose(symbol_bars, &s, &swing.setups, shortable, &limits, |a| {
            let rs = score::relative_strength_term(a.setup.direction(), s.ret20, benchmark_ret20);
            score::score(a, &s, rs, row.dollar_volume, swing.level_max_dist_pct)
        });
        match choice {
            Choice::Dropped { reason, .. } => drops.record_drop(&row.symbol, reason),
            Choice::Admitted {
                best,
                score,
                matched,
            } => picks.push(Pick {
                row,
                bars: symbol_bars,
                bar_facts,
                structure: s,
                best,
                score,
                matched,
            }),
        }
    }
    picks.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.row.dollar_volume.cmp(&a.row.dollar_volume))
            .then_with(|| a.row.symbol.cmp(&b.row.symbol))
    });
    let ranked = picks.len();

    // The walk. One calendar call covers every candidate; it fails open, as
    // in the movers funnel.
    let calendar = earnings
        .earnings(
            session,
            session + Duration::days(cfg.earnings_lookahead_days),
        )
        .await
        .map_err(|e| {
            tracing::warn!(error = %e, "earnings calendar unavailable; blackout fails open");
            drops.record_degraded(degraded::EARNINGS_CALENDAR_UNAVAILABLE);
        })
        .ok();
    let window_len = cfg.top_n.saturating_mul(3);
    let mut quotes = WalkQuotes::default();
    let first: Vec<String> = picks
        .iter()
        .take(window_len)
        .map(|p| p.row.symbol.clone())
        .collect();
    quotes.ask(snaps, first, &mut drops).await;

    let mut taken: HashMap<SetupFamily, usize> = HashMap::new();
    let full = |taken: &HashMap<SetupFamily, usize>, family: SetupFamily| {
        taken.get(&family).copied().unwrap_or(0) >= swing.max_per_setup
    };
    let mut out = Vec::new();
    for (i, p) in picks.iter().enumerate() {
        if out.len() >= cfg.top_n {
            break;
        }
        let sym = p.row.symbol.as_str();
        let family = p.best.setup.name.family();
        if full(&taken, family) {
            drops.record_drop(sym, drop_reason::SETUP_QUOTA_FULL);
            continue;
        }
        // Past every window asked so far (the quota dropped the picks
        // between): ask for the next, skipping the families already full,
        // whose picks the quota drops with no vendor call.
        if !quotes.failed && !quotes.asked.contains(sym) {
            let next: Vec<String> = picks[i..]
                .iter()
                .filter(|q| !full(&taken, q.best.setup.name.family()))
                .filter(|q| !quotes.asked.contains(&q.row.symbol))
                .take(window_len)
                .map(|q| q.row.symbol.clone())
                .collect();
            quotes.ask(snaps, next, &mut drops).await;
        }
        let quote = quotes.quotes.get(sym);
        // At the 08:30 scan the quote is a premarket one: a marketability
        // check is skipped while the market is closed (LESSONS), and the
        // dollar-volume floor stands for liquidity.
        //
        // `is_us_regular_hours` knows no half-days: on an early-close
        // session (13:00 ET, about 2-3 days a year) a quote stamped 13:00 to
        // 16:00 ET counts as regular hours, so its after-hours spread is
        // held to the cap. Stricter, never looser: it can drop a name the
        // rule would have skipped, never admit one it would have dropped.
        let spread_applied = quote.is_some_and(|q| stamped_in_regular_hours(q.at));
        if spread_applied {
            if let Err(reason) = filters::spread(quote, cfg.max_spread_bps) {
                drops.record_drop(sym, reason);
                continue;
            }
        }
        let next = calendar
            .as_deref()
            .and_then(|c| next_earnings(c, sym, session, now, true))
            .map(|e| e.date);
        if let Err(reason) = filters::earnings_blackout(next, session, cfg.earnings_blackout_days) {
            drops.record_drop(sym, reason);
            continue;
        }
        let since = now - Duration::days(cfg.news_days_back);
        let count = news
            .news(sym, since, cfg.news_min_articles as u32)
            .await
            .map(|n| n.len())
            .ok();
        if let Err(reason) = filters::news_available(count, cfg.news_min_articles) {
            drops.record_drop(sym, reason);
            continue;
        }
        *taken.entry(family).or_default() += 1;
        let walk = Walk {
            quote,
            spread_applied,
            next_earnings: next,
            recent_news: count,
        };
        out.push(CandidateOut {
            symbol: sym.to_string(),
            direction_hint: direction_hint(
                swing.hint,
                p.best.setup.direction(),
                p.row.broker.and_then(|b| b.shortable),
            ),
            rank_score: r6(p.score),
            rank_facts: rank_facts(p, benchmark_ret20, ca_index.as_ref(), answered, &walk),
        });
    }

    let req = CandidatesReq {
        scan_date: session,
        universe: i32::try_from(today.len()).unwrap_or(i32::MAX),
        ranked: i32::try_from(ranked).unwrap_or(i32::MAX),
        candidates: out,
        dropped: drops.counts().clone(),
    };
    Ok((req, drops))
}

/// The walk's quotes, from snapshots calls of one window of picks each.
#[derive(Default)]
struct WalkQuotes {
    /// Every symbol a call was made for, answered or not.
    asked: HashSet<String>,
    /// The quotes answered, by symbol.
    quotes: HashMap<String, QuoteFacts>,
    /// A call failed: the marker is recorded and no further call is made.
    failed: bool,
}

impl WalkQuotes {
    /// One snapshots call for `window`, its quotes merged into the rest.
    /// After a failed call, none: the spread fails open for the rest of
    /// the walk, and the marker counts once.
    async fn ask(&mut self, snaps: &impl SnapshotSource, window: Vec<String>, drops: &mut Drops) {
        if self.failed {
            return;
        }
        match snaps.snapshots(&window).await {
            Ok(list) => {
                for s in list {
                    if let Some(q) = s.quote {
                        self.quotes.insert(s.symbol, q);
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "snapshots unavailable; spread filter fails open");
                drops.record_degraded(degraded::SNAPSHOTS_UNAVAILABLE);
                self.failed = true;
            }
        }
        self.asked.extend(window);
    }
}

/// Whether a quote stamped `at` is a regular-hours one (09:30 to 16:00 New
/// York on a weekday; `common::session`).
fn stamped_in_regular_hours(at: DateTime<Utc>) -> bool {
    at.timestamp_nanos_opt()
        .is_some_and(common::session::is_us_regular_hours)
}

/// The side as core-api spells a direction hint.
fn side(direction: Direction) -> &'static str {
    match direction {
        Direction::Long => "long",
        Direction::Short => "short",
    }
}

/// The candidate's `direction_hint` (`IDEA_SWING_HINT`): the setup's side;
/// or, structurally, `long` only on a name the asset list says is not
/// shortable (`Some(false)`; unknown is no hint); or none. A hint binds at
/// the gate (`DirectionHintMismatch`).
fn direction_hint(
    hint: SwingHint,
    direction: Direction,
    shortable: Option<bool>,
) -> Option<String> {
    match hint {
        SwingHint::Setup => Some(side(direction).to_string()),
        SwingHint::Structural => {
            (shortable == Some(false)).then(|| side(Direction::Long).to_string())
        }
        SwingHint::Off => None,
    }
}

/// What the walk saw of a candidate.
struct Walk<'q> {
    quote: Option<&'q QuoteFacts>,
    spread_applied: bool,
    next_earnings: Option<NaiveDate>,
    recent_news: Option<usize>,
}

fn facts_json(f: &UniverseFacts) -> Value {
    json!({
        "asset_class": f.asset_class,
        "cap_tier": f.cap_tier,
        "market_cap_usd": f.market_cap_usd.map(r6),
        "sic_code": f.sic_code,
        "adv20": f.adv20.map(r6),
        "as_of": f.as_of,
    })
}

/// A swing candidate's `rank_facts` (plan item 14). The model never reads
/// it; the idea page shows it. Decimals through `r6`; no vendor free text.
fn rank_facts(
    p: &Pick,
    benchmark_ret20: Option<Decimal>,
    ca_index: Option<&CorporateActionIndex>,
    answered: Answered,
    walk: &Walk,
) -> Value {
    let o = |v: Option<Decimal>| v.map(r6);
    let setup = &p.best.setup;
    let s = &p.structure;
    let evidence: Map<String, Value> = setup
        .evidence
        .iter()
        .map(|(k, v)| (k.to_string(), json!(r6(*v))))
        .collect();
    // `acquirer` (null but for a merger that names one) lets a reader tell
    // a takeover from a fund reorganization (acquirer among the symbols)
    // without the feed; the index already leaves reorganizations out.
    let corporate_actions = ca_index.map(|index| {
        index
            .for_symbol(&p.row.symbol)
            .iter()
            .map(|a| {
                json!({
                    "kind": a.kind.as_str(),
                    "date": a.date,
                    "process_date": a.process_date,
                    "symbols": a.symbols,
                    "acquirer": a.acquirer,
                })
            })
            .collect::<Vec<_>>()
    });
    let legacy_composite =
        screener::composite_score(&screener::compute_signals(p.bars), p.row.change_pct);
    let matched: Vec<&str> = p.matched.iter().map(|n| n.as_str()).collect();
    let broker = p.row.broker;
    json!({
        "funnel": funnel::SWING_V1,
        "price": r6(p.row.close),
        "change_pct": r6(p.row.change_pct),
        "volume": r6(p.row.volume),
        "dollar_volume": r6(p.row.dollar_volume),
        "run_20d_pct": r6(p.bar_facts.run_20d_pct),
        "setup": {
            "name": setup.name.as_str(),
            "direction": side(setup.direction()),
            "level": r6(setup.level),
            "level_kind": setup.level_kind,
            "entry_zone": [r6(setup.entry_zone.0), r6(setup.entry_zone.1)],
            "invalidation": r6(setup.invalidation),
            "target_ref": r6(setup.target_ref),
            "geometry_rr": r6(p.best.geometry_rr),
            "score": r6(p.score),
            "evidence": evidence,
        },
        "setups_matched": matched,
        "structure": {
            "sma20": o(s.sma20),
            "sma50": o(s.sma50),
            "sma50_slope_10": o(s.sma50_slope_10),
            "atr14": o(s.atr14),
            "atr_pct": o(s.atr_pct),
            "h20": o(s.h20.map(|(h, _)| h)),
            "l20": o(s.l20.map(|(l, _)| l)),
            "ret20": o(s.ret20),
            "ret60": o(s.ret60),
            "rs20_vs_spy": o(s.ret20.zip(benchmark_ret20).map(|(own, b)| own - b)),
        },
        "facts": p.row.facts.as_ref().map(facts_json),
        "shortable": broker.and_then(|b| b.shortable),
        "easy_to_borrow": broker.and_then(|b| b.easy_to_borrow),
        "corporate_actions": corporate_actions,
        "exclusions_checked": {
            "asset_list": answered.asset_list,
            "universe_facts": answered.universe_facts,
            "corporate_actions": answered.corporate_actions,
        },
        "legacy_composite": r6(legacy_composite),
        "spread_bps": o(filters::spread_bps(walk.quote)),
        "spread_applied": walk.spread_applied,
        "quote_at": walk.quote.map(|q| q.at),
        "next_earnings": walk.next_earnings,
        "recent_news": walk.recent_news,
        "note": NOTE,
    })
}
