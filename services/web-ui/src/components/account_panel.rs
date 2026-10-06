//! The account panel: equity, P&L, and the equity curve, as the broker reports
//! them.
//!
//! **Account-wide, and labelled so.** Every figure here is an account-level
//! broker fact (CLAUDE.md principle #9): the platform runs one broker account
//! and one operator, and these numbers are never partitioned per user. The
//! header says "account-wide" for that reason — it is not decoration.
//!
//! **Three states, never two.** The two routes behind this panel live on
//! core-api's *submit* router, which is mounted only when the order path is
//! armed. A disarmed deployment answers 404, and the fetch fails. So the panel
//! distinguishes:
//!
//! - `Ready` — we asked the broker and this is the answer
//! - `Unavailable` — we could not ask (disarmed, core-api down, decode skew)
//! - `Loading` — we have not asked yet
//!
//! Collapsing `Unavailable` into a zero would print `$0.00` and a green
//! `+0.00%` over an account nobody managed to read. That is exactly SP3
//! finding B5, where core-api's "we do not know" was rendered as a reassuring
//! green "Clean sweep" — the recurring shape being a guarantee that is real in
//! the code with nothing forcing its *input* to match.
//!
//! **`use_resource`, not `use_server_future`.** This panel mounts on a screen
//! behind `RequireAuth`. A second suspending `use_server_future` under that
//! tree reintroduces the dioxus#2389 hydration failure that left every authed
//! route permanently non-interactive after a fresh full-page load, and which
//! hid for two whole slices because logging in navigates client-side and skips
//! hydration entirely. Do not "simplify" these fetches into `use_server_future`.

use dioxus::prelude::*;
use rust_decimal::Decimal;

use crate::api::{self, EquityView, PortfolioHistoryView};

/// The period the panel asks for. `1A` (one year) rather than `all`: Alpaca's
/// `base_value` is the equity at the *start of the requested period*, not the
/// account's lifetime funding, so the window and the label have to agree.
/// Alpaca's period code for one year. A wire value: never shown to the
/// operator, who reads "past year" (UI review: "1A" leaked into the copy).
pub const PERIOD: &str = "1A";
/// Daily samples. Enough resolution for a year-wide curve a few hundred pixels
/// across, and far fewer points than the minute timeframes.
pub const TIMEFRAME: &str = "1D";

/// A money delta plus the percentage it represents.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub amount: Decimal,
    /// `None` when the base is zero — a percentage against nothing is
    /// undefined, and rendering `0.00%` there would be a fabricated fact.
    pub pct: Option<Decimal>,
}

/// What the panel can be showing at any moment.
#[derive(Debug, Clone, PartialEq)]
pub enum AccountState {
    Loading,
    /// We could not read the account. Carries operator-facing copy explaining
    /// which read failed, never a number.
    Unavailable(String),
    Ready(Box<Figures>),
}

/// The resolved, display-ready account figures.
#[derive(Debug, Clone, PartialEq)]
pub struct Figures {
    pub equity: Decimal,
    /// Change since the previous trading day's close.
    pub session: Option<Change>,
    /// Change since the start of [`PERIOD`]. `None` when the vendor omitted
    /// `base_value` or it did not parse.
    pub period: Option<Change>,
    /// Equity samples for the curve, gaps already dropped.
    pub curve: Vec<f64>,
}

/// Parse a money string exactly. `from_str_exact` rather than `from_str`
/// because the latter silently truncates excess scale, and a number this panel
/// subtracts from another should fail loudly rather than quietly shift.
pub fn parse_money(raw: &str) -> Option<Decimal> {
    Decimal::from_str_exact(raw.trim()).ok()
}

/// `value - base`, with the percentage that represents against `base`.
pub fn change_against(value: Decimal, base: Decimal) -> Change {
    let amount = value - base;
    let pct = if base.is_zero() {
        None
    } else {
        (amount / base).checked_mul(Decimal::ONE_HUNDRED)
    };
    Change { amount, pct }
}

/// Fold the two fetches into one state.
///
/// Equity is required: without it there is no panel, whatever the history call
/// did. History is optional — a missing curve degrades the panel, it does not
/// invalidate the equity reading — so a failed history fetch still yields
/// `Ready`, just without `period` or `curve`.
pub fn resolve(
    equity: Option<Result<EquityView, String>>,
    history: Option<Result<PortfolioHistoryView, String>>,
) -> AccountState {
    let Some(equity) = equity else {
        return AccountState::Loading;
    };
    let equity = match equity {
        Ok(view) => view,
        Err(why) => return AccountState::Unavailable(why),
    };
    let Some(now) = parse_money(&equity.equity) else {
        return AccountState::Unavailable(
            "core-api returned an equity figure this build could not parse".to_string(),
        );
    };

    let session = parse_money(&equity.last_equity).map(|last| change_against(now, last));

    // A history failure is deliberately not fatal; see the doc comment.
    let history = match history {
        Some(Ok(h)) => Some(h),
        _ => None,
    };
    let period = history
        .as_ref()
        .and_then(|h| h.base_value.as_deref())
        .and_then(parse_money)
        .map(|base| change_against(now, base));
    let curve = history
        .map(|h| trim_pre_funding(h.equity.into_iter().flatten().collect()))
        .unwrap_or_default();

    AccountState::Ready(Box::new(Figures {
        equity: now,
        session,
        period,
        curve,
    }))
}

/// What the P&L breakdown can be showing (`F-14`).
///
/// Three states for the same reason the panel above has three: the breakdown
/// is served by the submit router, which a disarmed deployment does not mount.
/// An empty breakdown and an unreadable one are different facts and must not
/// render alike.
#[derive(Debug, Clone, PartialEq)]
pub enum BreakdownState {
    Loading,
    Unavailable(String),
    Ready(api::AccountPnlView),
}

/// Fold the breakdown fetch into one state.
pub fn resolve_breakdown(pnl: Option<Result<api::AccountPnlView, String>>) -> BreakdownState {
    match pnl {
        None => BreakdownState::Loading,
        Some(Err(why)) => BreakdownState::Unavailable(why),
        Some(Ok(view)) => BreakdownState::Ready(view),
    }
}

/// Render a money string from the wire.
///
/// Parses to `Decimal` for the grouped, signed presentation, and falls back to
/// the RAW string when it will not parse. Never a dash and never a zero: a
/// figure this build cannot format is still a figure the broker charged, and
/// showing the operator the untouched token is more useful than hiding it.
pub fn money_from_wire(raw: &str) -> String {
    match parse_money(raw) {
        Some(d) => format_signed_money(d),
        None => raw.to_string(),
    }
}

/// All-time P&L: equity minus net lifetime funding.
///
/// `None` whenever funding is unknown or unparseable, and that is the whole
/// point of the signature. Funding is absent until the reconcile sweep has read
/// a journal, and substituting zero would report the entire account balance as
/// profit — on this account, $30,000 of "profit" that is simply the deposit.
pub fn all_time_pnl(equity: Decimal, funding_total: Option<&str>) -> Option<Decimal> {
    let funding = parse_money(funding_total?)?;
    Some(equity - funding)
}

/// Tone for a money string from the wire; neutral when it will not parse,
/// because colouring an unparsed token green or red would assert a sign this
/// build did not actually read.
pub fn tone_from_wire(raw: &str) -> &'static str {
    match parse_money(raw) {
        Some(d) => tone_class(d),
        None => "text-slate-600",
    }
}

/// Drop the run of zero samples at the *front* of an equity series.
///
/// Alpaca's window is calendar-based, so a period longer than the account's
/// life is padded at the front with days the account did not exist. Those days
/// come back as `0.0`, **not** `null` — measured on the live paper account,
/// where a `period=1A` request returned 252 samples of which the first 140
/// were zeros and none were null. A null-filter therefore does not remove
/// them, and drawing them makes the chart useless: the funding step from 0 to
/// 30,000 owns the entire vertical range and squeezes every real movement into
/// a few pixels at the top.
///
/// Only *leading* zeros are dropped. A zero appearing after the account has
/// been funded is a real, catastrophic reading and must stay on the chart.
pub fn trim_pre_funding(samples: Vec<f64>) -> Vec<f64> {
    let first_real = samples.iter().position(|v| *v != 0.0);
    match first_real {
        Some(i) => samples[i..].to_vec(),
        // Every sample is zero: an unfunded account. There is nothing to draw,
        // and pretending otherwise would invent a flat line at zero.
        None => Vec::new(),
    }
}

/// Group a dollar amount with thousands separators, two decimal places, no
/// sign. `rust_decimal` has no locale formatter and pulling a crate in for one
/// panel is not worth it.
pub fn format_money_abs(value: Decimal) -> String {
    let rounded = value.abs().round_dp(2);
    let text = format!("{rounded:.2}");
    let (whole, frac) = text.split_once('.').unwrap_or((text.as_str(), "00"));
    let mut grouped = String::new();
    for (i, ch) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    format!("${grouped}.{frac}")
}

/// A signed money delta, e.g. `+$2,209.83` / `-$9.17`. Zero renders unsigned.
pub fn format_signed_money(value: Decimal) -> String {
    let body = format_money_abs(value);
    if value.is_zero() {
        body
    } else if value.is_sign_negative() {
        format!("-{body}")
    } else {
        format!("+{body}")
    }
}

/// A signed percentage to two places, e.g. `+7.37%`.
pub fn format_signed_pct(value: Decimal) -> String {
    let rounded = value.round_dp(2);
    let sign = if rounded.is_zero() {
        ""
    } else if rounded.is_sign_negative() {
        "-"
    } else {
        "+"
    };
    format!("{sign}{:.2}%", rounded.abs())
}

/// Tailwind classes for a figure that reads green up, red down, neutral flat.
pub fn tone_class(value: Decimal) -> &'static str {
    if value.is_zero() {
        "text-slate-600"
    } else if value.is_sign_negative() {
        "text-down"
    } else {
        "text-up"
    }
}

/// Build an SVG `points` attribute for the equity curve.
///
/// Returns `None` for fewer than two samples — one point is not a line, and an
/// empty `points` attribute renders as an invisible element rather than an
/// honest absence. A perfectly flat series draws down the vertical middle
/// instead of dividing by a zero range.
pub fn sparkline_points(series: &[f64], width: f64, height: f64) -> Option<String> {
    if series.len() < 2 {
        return None;
    }
    let min = series.iter().copied().fold(f64::INFINITY, f64::min);
    let max = series.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if !min.is_finite() || !max.is_finite() {
        return None;
    }
    let span = max - min;
    let step = width / (series.len() - 1) as f64;
    let points = series
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = i as f64 * step;
            // SVG y grows downward, so a higher equity is a smaller y.
            let y = if span == 0.0 {
                height / 2.0
            } else {
                height - ((v - min) / span) * height
            };
            format!("{x:.1},{y:.1}")
        })
        .collect::<Vec<_>>()
        .join(" ");
    Some(points)
}

/// Flatten a `ServerFnError` into operator-facing copy. The error's own text is
/// already the "<what> unavailable" string `forward_get_json` produced, or
/// "could not reach core-api"; neither leaks a body or a credential.
fn why(err: &ServerFnError) -> String {
    err.to_string()
}

/// The account panel. Fetches on its own so any screen can mount it.
#[component]
pub fn AccountPanel() -> Element {
    // `use_resource`, NOT `use_server_future` — see the module doc comment.
    let equity_res = use_resource(api::account_equity);
    let history_res =
        use_resource(|| api::portfolio_history(PERIOD.to_string(), TIMEFRAME.to_string()));

    let state = {
        let equity = equity_res.read().as_ref().map(|r| match r {
            Ok(view) => Ok(view.clone()),
            Err(e) => Err(why(e)),
        });
        let history = history_res.read().as_ref().map(|r| match r {
            Ok(view) => Ok(view.clone()),
            Err(e) => Err(why(e)),
        });
        resolve(equity, history)
    };

    rsx! {
        section { class: "mb-4 rounded-lg border border-slate-200 bg-white p-4",
            div { class: "mb-3 flex items-baseline justify-between",
                h2 { class: "text-sm font-semibold text-slate-600", "Account" }
                span { class: "text-xs text-slate-400",
                    "broker truth · account-wide · past year"
                }
            }
            match state {
                AccountState::Loading => rsx! {
                    p { class: "text-sm text-slate-400", "Loading account…" }
                },
                AccountState::Unavailable(why) => rsx! {
                    div { class: "rounded border border-amber-200 bg-amber-50 p-3",
                        p { class: "text-sm font-medium text-amber-800",
                            "Account figures unavailable"
                        }
                        p { class: "mt-1 text-xs text-amber-700", "{why}" }
                        p { class: "mt-1 text-xs text-amber-600",
                            "This is not a zero balance — the broker could not be read. \
                             These routes are mounted only when the order path is armed."
                        }
                    }
                },
                AccountState::Ready(figures) => rsx! { Ready { figures: *figures } },
            }
        }
    }
}

#[component]
fn Ready(figures: Figures) -> Element {
    let curve = sparkline_points(&figures.curve, 600.0, 64.0);
    rsx! {
        div { class: "flex flex-wrap items-baseline gap-x-8 gap-y-2",
            div {
                p { class: "text-xs uppercase tracking-wide text-slate-400", "Equity" }
                p { class: "text-2xl font-semibold text-slate-800",
                    "{format_money_abs(figures.equity)}"
                }
            }
            Figure { label: "Past year", change: figures.period.clone() }
            Figure { label: "Today".to_string(), change: figures.session.clone() }
        }
        match curve {
            Some(points) => rsx! {
                svg {
                    class: "mt-3 w-full",
                    view_box: "0 0 600 64",
                    preserve_aspect_ratio: "none",
                    height: "64",
                    role: "img",
                    "aria-label": "Account equity over the last year",
                    polyline {
                        points: "{points}",
                        fill: "none",
                        stroke: "currentColor",
                        "stroke-width": "1.5",
                        class: "text-sky-500",
                    }
                }
            },
            // Not an error: a young account legitimately has too few samples.
            None => rsx! {
                p { class: "mt-3 text-xs text-slate-400",
                    "Not enough history yet to draw a curve."
                }
            },
        }
        PnlBreakdown { equity: figures.equity }
    }
}

/// Where the P&L came from (`F-14`): realized P&L per symbol and the broker
/// costs already being recorded.
///
/// Fetches on its own rather than being threaded through [`resolve`], so a
/// failure here degrades the breakdown alone and leaves the equity figures
/// standing — the same choice the history fetch already makes, for the same
/// reason.
///
/// `use_resource`, NOT `use_server_future` (dioxus#2389) — see the module doc.
#[component]
fn PnlBreakdown(equity: Decimal) -> Element {
    let pnl_res = use_resource(api::account_pnl);
    let state = resolve_breakdown(pnl_res.read().as_ref().map(|r| match r {
        Ok(view) => Ok(view.clone()),
        Err(e) => Err(why(e)),
    }));

    rsx! {
        div { class: "mt-4 border-t border-slate-100 pt-3",
            p { class: "text-xs uppercase tracking-wide text-slate-400",
                "Where it came from"
            }
            match state {
                BreakdownState::Loading => rsx! {
                    p { class: "mt-2 text-sm text-slate-400", "Loading breakdown…" }
                },
                BreakdownState::Unavailable(why) => rsx! {
                    p { class: "mt-2 text-xs text-amber-700",
                        "Breakdown unavailable — {why}"
                    }
                },
                BreakdownState::Ready(view) => rsx! { BreakdownRows { view, equity } },
            }
        }
    }
}

#[component]
fn BreakdownRows(view: api::AccountPnlView, equity: Decimal) -> Element {
    let nothing = view.by_instrument.is_empty() && view.costs.is_empty();
    rsx! {
        if nothing {
            // An empty breakdown is a real answer, and is worded so it cannot be
            // mistaken for the failure case above.
            p { class: "mt-2 text-sm text-slate-500",
                "No closed positions and no broker costs recorded yet."
            }
        } else {
            dl { class: "mt-2 space-y-1",
                for row in view.by_instrument.iter() {
                    div { class: "flex items-baseline justify-between text-sm",
                        dt { class: "text-slate-600", "{row.instrument_id}" }
                        dd { class: "font-medium {tone_from_wire(&row.realized_pnl)}",
                            "{money_from_wire(&row.realized_pnl)}"
                        }
                    }
                }
                div { class: "flex items-baseline justify-between border-t border-slate-100 pt-1 text-sm",
                    dt { class: "font-medium text-slate-700", "Realized total" }
                    dd { class: "font-semibold {tone_from_wire(&view.realized_pnl_total)}",
                        "{money_from_wire(&view.realized_pnl_total)}"
                    }
                }
                for cost in view.costs.iter() {
                    div { class: "flex items-baseline justify-between text-sm",
                        dt { class: "text-slate-500", "{cost.label}" }
                        dd { class: "{tone_from_wire(&cost.net_amount)}",
                            "{money_from_wire(&cost.net_amount)}"
                        }
                    }
                }
            }
            match all_time_pnl(equity, view.funding_total.as_deref()) {
                Some(all_time) => rsx! {
                    div { class: "mt-2 flex items-baseline justify-between border-t border-slate-100 pt-1 text-sm",
                        dt { class: "font-medium text-slate-700", "All time (equity − funding)" }
                        dd { class: "font-semibold {tone_class(all_time)}",
                            "{format_signed_money(all_time)}"
                        }
                    }
                },
                // Said out loud rather than omitted: a missing line looks like
                // a design choice, and the operator should know the figure is
                // unavailable rather than uninteresting.
                None => rsx! {
                    p { class: "mt-2 text-xs text-slate-400",
                        "All-time P&L needs lifetime funding, which has not been read \
                         from the broker yet."
                    }
                },
            }
            // Stated, not implied. These costs carry no symbol and are batched
            // across trades, so they are NOT inside the per-symbol rows or the
            // realized total; allocating them would be invented.
            p { class: "mt-2 text-xs text-slate-400",
                "Broker costs are account-level and are not allocated to a symbol, \
                 so they sit beside the realized total rather than inside it."
            }
        }
    }
}

#[component]
fn Figure(label: String, change: Option<Change>) -> Element {
    rsx! {
        div {
            p { class: "text-xs uppercase tracking-wide text-slate-400", "{label}" }
            match change {
                Some(change) => {
                    let tone = tone_class(change.amount);
                    rsx! {
                        p { class: "text-lg font-semibold {tone}",
                            "{format_signed_money(change.amount)}"
                            match change.pct {
                                Some(pct) => rsx! {
                                    span { class: "ml-2 text-sm font-normal",
                                        "{format_signed_pct(pct)}"
                                    }
                                },
                                None => rsx! {},
                            }
                        }
                    }
                }
                // A dash, not a zero: the figure is absent, not flat.
                None => rsx! { p { class: "text-lg font-semibold text-slate-300", "—" } },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn equity(equity: &str, last: &str) -> EquityView {
        EquityView {
            equity: equity.to_string(),
            last_equity: last.to_string(),
        }
    }

    fn history(base: Option<&str>, series: Vec<Option<f64>>) -> PortfolioHistoryView {
        PortfolioHistoryView {
            base_value: base.map(str::to_string),
            equity: series,
        }
    }

    // --- the three states -------------------------------------------------

    #[test]
    fn nothing_fetched_yet_is_loading() {
        assert_eq!(resolve(None, None), AccountState::Loading);
    }

    #[test]
    fn a_failed_equity_read_is_unavailable_not_zero() {
        let state = resolve(Some(Err("account equity unavailable".into())), None);
        match state {
            AccountState::Unavailable(why) => assert!(why.contains("unavailable")),
            other => panic!("a failed read must not resolve to figures: {other:?}"),
        }
    }

    /// The SP3 B5 shape, asserted directly: "we could not ask" must never
    /// become a number. If this ever fails, the panel is lying about an
    /// account nobody read.
    #[test]
    fn an_unavailable_account_carries_no_figures_at_all() {
        let state = resolve(Some(Err("could not reach core-api".into())), None);
        assert!(
            !matches!(state, AccountState::Ready(_)),
            "an unreadable account must never resolve to Ready"
        );
    }

    #[test]
    fn a_successful_read_is_ready() {
        let state = resolve(Some(Ok(equity("32209.83", "32219.00"))), None);
        assert!(matches!(state, AccountState::Ready(_)));
    }

    // --- history is optional, equity is not -------------------------------

    #[test]
    fn a_failed_history_still_yields_equity() {
        let state = resolve(
            Some(Ok(equity("32209.83", "32219.00"))),
            Some(Err("portfolio history unavailable".into())),
        );
        let AccountState::Ready(f) = state else {
            panic!("a history failure must not invalidate a good equity read")
        };
        assert_eq!(f.equity, Decimal::from_str_exact("32209.83").unwrap());
        assert!(f.period.is_none(), "no history means no period figure");
        assert!(f.curve.is_empty());
        assert!(
            f.session.is_some(),
            "session comes from equity, not history"
        );
    }

    #[test]
    fn an_absent_base_value_leaves_the_period_figure_absent() {
        let state = resolve(
            Some(Ok(equity("100.00", "100.00"))),
            Some(Ok(history(None, vec![Some(1.0), Some(2.0)]))),
        );
        let AccountState::Ready(f) = state else {
            panic!("expected Ready")
        };
        assert!(f.period.is_none());
        assert_eq!(f.curve, vec![1.0, 2.0], "the curve survives a missing base");
    }

    #[test]
    fn unparseable_equity_is_unavailable_rather_than_guessed() {
        let state = resolve(Some(Ok(equity("not-a-number", "1.00"))), None);
        assert!(matches!(state, AccountState::Unavailable(_)));
    }

    #[test]
    fn null_samples_are_dropped_not_drawn_as_zero() {
        let state = resolve(
            Some(Ok(equity("10.00", "10.00"))),
            Some(Ok(history(
                Some("10.00"),
                vec![Some(1.0), None, Some(3.0), None],
            ))),
        );
        let AccountState::Ready(f) = state else {
            panic!("expected Ready")
        };
        assert_eq!(f.curve, vec![1.0, 3.0]);
    }

    // --- pre-funding padding (found on live data, not in review) ---------

    #[test]
    fn leading_pre_funding_zeros_are_dropped() {
        assert_eq!(
            trim_pre_funding(vec![0.0, 0.0, 0.0, 30000.0, 32219.0]),
            vec![30000.0, 32219.0]
        );
    }

    /// The real shape: Alpaca pads a `period=1A` window with calendar days the
    /// account did not exist, as `0.0` rather than `null`.
    #[test]
    fn a_year_window_on_a_young_account_keeps_only_the_funded_days() {
        let mut series = vec![0.0; 140];
        series.extend([30000.0, 31000.0, 32219.0]);
        let trimmed = trim_pre_funding(series);
        assert_eq!(trimmed.len(), 3);
        assert_eq!(trimmed[0], 30000.0);
    }

    /// A zero *after* funding is a real reading — a wiped account — and must
    /// not be silently trimmed away.
    #[test]
    fn an_interior_zero_is_real_data_and_survives() {
        assert_eq!(
            trim_pre_funding(vec![0.0, 100.0, 0.0, 50.0]),
            vec![100.0, 0.0, 50.0]
        );
    }

    #[test]
    fn an_entirely_unfunded_series_draws_nothing_rather_than_a_flat_zero() {
        assert!(trim_pre_funding(vec![0.0; 10]).is_empty());
        assert!(sparkline_points(&trim_pre_funding(vec![0.0; 10]), 600.0, 64.0).is_none());
    }

    #[test]
    fn resolve_trims_the_padding_before_it_reaches_the_curve() {
        let mut series: Vec<Option<f64>> = vec![Some(0.0); 5];
        series.extend([Some(10.0), Some(20.0)]);
        let state = resolve(
            Some(Ok(equity("20.00", "10.00"))),
            Some(Ok(history(Some("10.00"), series))),
        );
        let AccountState::Ready(f) = state else {
            panic!("expected Ready")
        };
        assert_eq!(
            f.curve,
            vec![10.0, 20.0],
            "padding must not reach the chart"
        );
    }

    // --- the money path ---------------------------------------------------

    /// The reason `base_value` crosses the wire as a string. A vendor figure
    /// with more significant digits than an f64 can hold must survive intact;
    /// real dollar amounts cannot catch this regression, so the value is
    /// synthetic on purpose.
    #[test]
    fn base_value_keeps_precision_no_f64_could_hold() {
        let exact = "30000.000000000000001";
        assert_ne!(
            exact.parse::<f64>().unwrap().to_string(),
            exact,
            "if an f64 can round-trip this, the test proves nothing"
        );
        let state = resolve(
            Some(Ok(equity("30000.000000000000002", "30000.0"))),
            Some(Ok(history(Some(exact), vec![]))),
        );
        let AccountState::Ready(f) = state else {
            panic!("expected Ready")
        };
        assert_eq!(
            f.period.unwrap().amount,
            Decimal::from_str_exact("0.000000000000001").unwrap(),
            "the difference survives only if neither side went through f64"
        );
    }

    #[test]
    fn change_against_computes_amount_and_percent() {
        let c = change_against(
            Decimal::from_str_exact("32209.83").unwrap(),
            Decimal::from_str_exact("30000").unwrap(),
        );
        assert_eq!(c.amount, Decimal::from_str_exact("2209.83").unwrap());
        assert_eq!(format_signed_pct(c.pct.unwrap()), "+7.37%");
    }

    #[test]
    fn a_zero_base_yields_no_percentage_rather_than_zero_percent() {
        let c = change_against(Decimal::from_str_exact("5").unwrap(), Decimal::ZERO);
        assert_eq!(c.amount, Decimal::from_str_exact("5").unwrap());
        assert!(
            c.pct.is_none(),
            "a percentage of nothing is undefined, not 0.00%"
        );
    }

    #[test]
    fn parse_money_rejects_junk_and_accepts_plain_decimals() {
        assert!(parse_money("  32209.83 ").is_some());
        assert!(parse_money("").is_none());
        assert!(parse_money("$32,209.83").is_none());
    }

    // --- formatting -------------------------------------------------------

    #[test]
    fn money_groups_thousands() {
        let f = |s: &str| format_money_abs(Decimal::from_str_exact(s).unwrap());
        assert_eq!(f("32209.83"), "$32,209.83");
        assert_eq!(f("0"), "$0.00");
        assert_eq!(f("999"), "$999.00");
        assert_eq!(f("1000"), "$1,000.00");
        assert_eq!(f("1234567.5"), "$1,234,567.50");
    }

    #[test]
    fn signed_money_marks_direction_and_leaves_zero_unsigned() {
        let f = |s: &str| format_signed_money(Decimal::from_str_exact(s).unwrap());
        assert_eq!(f("2209.83"), "+$2,209.83");
        assert_eq!(f("-9.17"), "-$9.17");
        assert_eq!(f("0"), "$0.00");
    }

    #[test]
    fn tone_is_neutral_at_zero() {
        let t = |s: &str| tone_class(Decimal::from_str_exact(s).unwrap());
        assert_eq!(t("0"), "text-slate-600");
        assert_ne!(t("1"), t("-1"));
    }

    // --- the curve --------------------------------------------------------

    #[test]
    fn one_point_is_not_a_line() {
        assert!(sparkline_points(&[1.0], 600.0, 64.0).is_none());
        assert!(sparkline_points(&[], 600.0, 64.0).is_none());
    }

    #[test]
    fn a_rising_series_ends_higher_on_screen_than_it_starts() {
        let points = sparkline_points(&[1.0, 2.0, 3.0], 600.0, 64.0).unwrap();
        let ys: Vec<f64> = points
            .split(' ')
            .map(|p| p.split_once(',').unwrap().1.parse().unwrap())
            .collect();
        assert!(
            ys[0] > ys[2],
            "SVG y grows downward, so a rising equity must end at a smaller y: {ys:?}"
        );
        assert_eq!(ys[0], 64.0);
        assert_eq!(ys[2], 0.0);
    }

    #[test]
    fn a_flat_series_draws_down_the_middle_instead_of_dividing_by_zero() {
        let points = sparkline_points(&[5.0, 5.0, 5.0], 600.0, 64.0).unwrap();
        for p in points.split(' ') {
            assert_eq!(p.split_once(',').unwrap().1, "32.0");
        }
    }

    #[test]
    fn x_spans_the_full_width() {
        let points = sparkline_points(&[1.0, 2.0, 3.0], 600.0, 64.0).unwrap();
        let xs: Vec<&str> = points
            .split(' ')
            .map(|p| p.split_once(',').unwrap().0)
            .collect();
        assert_eq!(xs.first().unwrap(), &"0.0");
        assert_eq!(xs.last().unwrap(), &"600.0");
    }

    // --- F-14: the P&L breakdown -----------------------------------------

    fn pnl(
        by_instrument: &[(&str, &str)],
        total: &str,
        costs: &[(i16, &str, &str)],
        costs_total: &str,
    ) -> api::AccountPnlView {
        api::AccountPnlView {
            by_instrument: by_instrument
                .iter()
                .map(|(id, v)| api::InstrumentPnlView {
                    instrument_id: id.to_string(),
                    realized_pnl: v.to_string(),
                })
                .collect(),
            realized_pnl_total: total.to_string(),
            costs: costs
                .iter()
                .map(|(kind, label, amount)| api::CostView {
                    kind: *kind,
                    label: label.to_string(),
                    net_amount: amount.to_string(),
                })
                .collect(),
            costs_total: costs_total.to_string(),
            funding_total: None,
            account_wide: true,
        }
    }

    fn pnl_funded(
        by_instrument: &[(&str, &str)],
        total: &str,
        funding: Option<&str>,
    ) -> api::AccountPnlView {
        api::AccountPnlView {
            funding_total: funding.map(str::to_string),
            ..pnl(by_instrument, total, &[], "0")
        }
    }

    #[test]
    fn nothing_fetched_yet_is_a_loading_breakdown() {
        assert_eq!(resolve_breakdown(None), BreakdownState::Loading);
    }

    /// The SP3 B5 shape: a failed read must never render as an empty — and
    /// therefore reassuring — breakdown.
    #[test]
    fn a_failed_breakdown_read_is_unavailable_not_empty() {
        match resolve_breakdown(Some(Err("account P&L unavailable".into()))) {
            BreakdownState::Unavailable(why) => assert!(why.contains("unavailable")),
            other => panic!("a failed read must not resolve to rows: {other:?}"),
        }
    }

    #[test]
    fn money_from_the_wire_is_grouped_and_signed() {
        assert_eq!(money_from_wire("1234.5"), "+$1,234.50");
        assert_eq!(money_from_wire("-0.04"), "-$0.04");
        assert_eq!(money_from_wire("0"), "$0.00");
    }

    /// A token this build cannot parse is shown RAW rather than dropped or
    /// zeroed — it is still money the broker moved.
    #[test]
    fn an_unparseable_amount_is_shown_verbatim_and_toned_neutral() {
        assert_eq!(money_from_wire("1e5"), "1e5");
        assert_eq!(tone_from_wire("1e5"), "text-slate-600");
    }

    #[test]
    fn per_symbol_rows_and_the_total_are_rendered() {
        let html = crate::testing::render(
            BreakdownRows,
            BreakdownRowsProps {
                view: pnl(
                    &[("BTC-USD.X", "1234.5"), ("AAPL.US", "-20")],
                    "1214.5",
                    &[],
                    "0",
                ),
                equity: "1000".parse().unwrap(),
            },
        );
        assert!(html.contains("BTC-USD.X"), "{html}");
        assert!(html.contains("+$1,234.50"), "{html}");
        assert!(html.contains("AAPL.US"), "{html}");
        assert!(html.contains("-$20.00"), "{html}");
        assert!(html.contains("Realized total"), "{html}");
    }

    /// The costs must be visible AND visibly separate. Before this panel
    /// existed, `account_costs::totals_by_kind` had never had a caller — every
    /// fee the reconcile sweep recorded was invisible to the operator.
    #[test]
    fn costs_render_with_their_label_and_are_stated_as_unallocated() {
        let html = crate::testing::render(
            BreakdownRows,
            BreakdownRowsProps {
                view: pnl(
                    &[("SPY.US", "10")],
                    "10",
                    &[(2, "Equity regulatory fee", "-0.01")],
                    "-0.01",
                ),
                equity: "1000".parse().unwrap(),
            },
        );
        assert!(html.contains("Equity regulatory fee"), "{html}");
        assert!(html.contains("-$0.01"), "{html}");
        assert!(
            html.contains("not allocated to a symbol"),
            "the refusal to allocate must be stated, not implied: {html}"
        );
    }

    /// An empty account is a real answer and must be worded so it cannot be
    /// read as the failure case.
    #[test]
    fn an_empty_breakdown_says_so_rather_than_rendering_blank() {
        let html = crate::testing::render(
            BreakdownRows,
            BreakdownRowsProps {
                view: pnl(&[], "0", &[], "0"),
                equity: "1000".parse().unwrap(),
            },
        );
        assert!(html.contains("No closed positions"), "{html}");
        assert!(
            !html.contains("unavailable"),
            "an empty account must not read as a failed read: {html}"
        );
    }

    // --- F-14a: all-time P&L ---------------------------------------------

    #[test]
    fn all_time_pnl_is_equity_minus_funding() {
        let got = all_time_pnl("31234.56".parse().unwrap(), Some("30000"));
        assert_eq!(got, Some("1234.56".parse().unwrap()));
    }

    /// The defect this signature exists to prevent. With funding unknown, an
    /// assumed zero would report the whole balance as profit.
    #[test]
    fn unknown_funding_yields_no_figure_rather_than_the_whole_balance() {
        assert_eq!(all_time_pnl("30000".parse().unwrap(), None), None);
        assert_eq!(all_time_pnl("30000".parse().unwrap(), Some("junk")), None);
    }

    /// Zero funding is a real reading and must still produce a figure — it is
    /// only the ABSENCE of a reading that suppresses the line.
    #[test]
    fn zero_funding_still_produces_a_figure() {
        assert_eq!(
            all_time_pnl("42".parse().unwrap(), Some("0")),
            Some("42".parse().unwrap())
        );
    }

    #[test]
    fn the_all_time_line_renders_when_funding_is_known() {
        let html = crate::testing::render(
            BreakdownRows,
            BreakdownRowsProps {
                view: pnl_funded(&[("SPY.US", "10")], "10", Some("30000")),
                equity: "31234.56".parse().unwrap(),
            },
        );
        assert!(html.contains("All time"), "{html}");
        assert!(html.contains("+$1,234.56"), "{html}");
    }

    /// Absent funding must say so, not silently drop the line — a missing row
    /// reads as a design choice rather than a missing fact.
    #[test]
    fn absent_funding_says_so_instead_of_omitting_the_line() {
        let html = crate::testing::render(
            BreakdownRows,
            BreakdownRowsProps {
                view: pnl_funded(&[("SPY.US", "10")], "10", None),
                equity: "31234.56".parse().unwrap(),
            },
        );
        assert!(html.contains("has not been read"), "{html}");
        assert!(
            !html.contains("+$31,234.56"),
            "the balance must never be shown as profit: {html}"
        );
    }
}
