//! The `/factory/:id` screen: full detail for one strategy id — the latest
//! version's spec plus every promotion attempt ever recorded against it
//! (`api::strategy`, `api::strategy_promotions`, proxies to core-api's
//! `GET /strategies/{id}` and `GET /strategies/{id}/promotions`).
//!
//! **Strict React parity is the spec for this screen**
//! (`web/src/screens/StrategyDetail.tsx`): a spec summary (`spec_version`,
//! `kind`, universe, risk caps — each rendered only if present) with a
//! collapsible raw-JSON dump, and a promotion history (newest first, as
//! `api::strategy_promotions` already returns it) with a verdict chip, a
//! backtest line, and every violation.
//!
//! **`web/` was deleted in SP5** (this file's own `web/src/...` citations
//! point at a tree that no longer exists in the working copy). Its last
//! state is preserved at commit `be6220a`.
//!
//! **The two fetches are independent, on purpose — a deliberate departure
//! from the React source's own `Promise.all`.** `GET /strategies/{id}` 404s
//! for an unknown id — a real error, "no such strategy". `GET
//! /strategies/{id}/promotions` answers `Ok(vec![])` for the identical id
//! when the strategy exists but was never promoted — a normal, empty
//! result, not an error (see `api::strategy`'s and `api::strategy_promotions`'s
//! own doc comments). The React reference collapses both into one `error`
//! state via a single `Promise.all().catch()`, which happens to be safe
//! today only because `listPromotions` has no failure mode of its own to
//! surface differently. Two separate `use_resource`s here, each reduced
//! through the same [`FetchOutcome`] `screens::factory` already uses for
//! exactly this reason, keep "couldn't ask" and "asked, got nothing" apart
//! for both resources independently — see `screens::factory::FetchOutcome`'s
//! doc for the B4-BL6 shape this guards against (a failure banner sitting
//! over — or instead of — a specific, false empty-state claim).
//!
//! **`use_resource`, never `use_server_future`** — same hydration-crash
//! rationale as `screens::factory` and `components::NavHeader`: this screen
//! is mounted behind `RequireAuth` + `NavHeader`, both of which already use
//! `use_resource`, and a suspending hook here would reintroduce the
//! Dioxus 0.7.9 fullstack bug documented on `crate::auth::RequireAuth`.
//!
//! **Violations are externally tagged.** Every violation is decoded via
//! `factory::types::violation_kind` / `violation_detail` — never re-derived
//! here — and every violation renders, including one whose variant name
//! this module has never seen ([`format_violation`]'s own tests cover this
//! directly).
//!
//! **Two provenances, never blended (`F-13`).** core-api decides a promotion
//! itself: it recomputes the geometry, runs its own backtest, and writes the
//! result over `report->'backtest'` and `report->'violations'` — moving what
//! the submitter sent to `claimed_backtest` / `claimed_violations` rather than
//! dropping it. This screen renders both, and always says which is which: the
//! authoritative pair in the ordinary weight, the claim muted and labelled.
//! Rendering only the authoritative half (what this screen did until
//! 2026-08-22) hides exactly the comparison CLAUDE.md's "never trust
//! model-stated numbers" rule exists to make — a `StatedNeqRecomputed` the
//! submitter reported against itself appears on no other surface — and, on the
//! path where core-api could not verify a backtest at all, showed **no**
//! backtest line where a claimed one existed, which reads as "no number" when
//! the truth is "a number nobody stood behind".
//!
//! **Raw JSON renders as a text node — no raw-HTML injection escape hatch is
//! used anywhere in this file.** `spec` is LLM-authored content (an
//! architect-model output) reaching a browser; `name` and similar free-text
//! fields inside it must never be interpreted as markup. `rsx!`'s `"{raw}"`
//! text interpolation is always a text node, so this holds by construction —
//! confirmed directly against this file, not just assumed by convention.
//!
//! **Known parity break: the raw spec JSON dump renders its keys in
//! alphabetical order, not wire order.** `serde_json::Map` is `BTreeMap`-
//! backed unless the `preserve_order` feature is enabled, and it is not
//! enabled anywhere in this workspace — so `serde_json::to_string_pretty`
//! below alphabetizes every object, top level and nested, the moment it
//! walks the already-deserialized `Value`. A real spec written as
//! `spec_version, id, name, kind, universe, risk` therefore renders as `id,
//! kind, name, risk, spec_version, universe`. React's own
//! `JSON.stringify(spec, null, 2)` walks a JS object, which preserves
//! insertion order, so the `.tsx` reference shows wire order — this is a
//! real, silent-by-default difference under a strict-parity scope, not
//! present in the `.tsx` source. No key or value is lost or altered, only
//! reordered. **Deliberately not fixed by turning `preserve_order` on**:
//! that feature applies workspace-wide through Cargo feature unification,
//! so it would change `serde_json::Map` to an `IndexMap`-backed type for
//! every crate that touches an opaque `Value` — `core-api`, `agent-runner`,
//! and the order path included — trading one cosmetic UI ordering
//! difference for a behavioral change across services that parse untrusted
//! upstream jsonb none of which have been reviewed for order-sensitivity.
//! That trade is wrong for a display-only screen to force on the rest of
//! the workspace. Same reasoning `factory::types::violation_kind` already
//! documents for the identical root cause (`factory/types.rs`'s
//! port-fidelity note on `Map`'s default iteration order); pinned directly
//! by [`spec_json_pretty`]'s own test below rather than left to rot
//! silently if someone flips the feature on later without reading this.
//!
//! **Known gap vs. the React reference:** navigating in place from
//! `/factory/A` to `/factory/B` (e.g. via browser back/forward) while this
//! screen stays mounted does not refetch. The `id` route param is a plain
//! `String` prop, not a tracked `Signal`; `use_resource`'s auto-restart
//! fires on a *reactive* read changing (see `screens::factory::status`'s use
//! of `use_signal` for the working example), and a plain prop read has no
//! such tracking. React's `useEffect(..., [id])` does refetch on this path.
//! Nothing in this app's own navigation graph reaches this case today — the
//! only way onto this screen is `screens::factory`'s row links or a direct
//! URL, and this screen links only up to `/factory` and `/`, never to
//! another id — so it is not fixed here rather than adding an id-tracking
//! signal for a path nothing exercises.

use dioxus::prelude::*;
use serde_json::{Map, Value};

use crate::api;
use crate::app::Route;
use crate::factory::types::{
    status_label, violation_detail, violation_kind, BacktestSummary, PromotionRow, StrategyPnlView,
    StrategyRow, StrategyStatus, Verdict,
};

/// Fallback text for a missing scalar field — matches the React reference's
/// `?? "—"` verbatim (`StrategyDetail.tsx`).
const DASH: &str = "—";

fn or_dash(v: &Option<String>) -> &str {
    v.as_deref().unwrap_or(DASH)
}

/// A JSON scalar (string, number, or bool) rendered as display text
/// verbatim — no float parsing, no reformatting (CLAUDE.md #4). `null`,
/// arrays, and objects are not scalars for this purpose and yield `None`,
/// same as the React reference treating `undefined`/non-primitive fields as
/// absent.
///
/// Strings pass through byte-for-byte — this is what keeps a decimal string
/// like `"2.10"` exact. Numbers use `serde_json::Number`'s own `Display`,
/// which reproduces the digits `serde_json` parsed from the wire rather than
/// routing the value through `f64` arithmetic of this module's own.
fn scalar_display(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Null | Value::Array(_) | Value::Object(_) => None,
    }
}

fn obj_scalar(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key).and_then(scalar_display)
}

/// `spec.universe`, extracted for display. `Some` only when `spec.universe`
/// itself is present — an empty `symbols` list still renders the universe
/// line (matching React, which renders on `if (spec.universe)` regardless
/// of `symbols`' length).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct UniverseSummary {
    asset_class: Option<String>,
    symbols: Vec<String>,
}

/// `spec.risk`, extracted for display. Same presence rule as
/// [`UniverseSummary`], for `spec.risk`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct RiskSummary {
    max_positions: Option<String>,
    max_gross_exposure: Option<String>,
    daily_loss_kill_pct: Option<String>,
    max_drawdown_kill_pct: Option<String>,
}

/// A display-ready summary of an opaque spec `Value`'s top-level fields —
/// every field optional, extraction never fails on an unfamiliar spec shape
/// (v0.1 vs v0.2, or a future version). Mirrors the React reference's inline
/// `spec.spec_version ?? "—"` etc. (`StrategyDetail.tsx`) as a pure,
/// independently testable function rather than inline JSX.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct SpecSummary {
    spec_version: Option<String>,
    kind: Option<String>,
    name: Option<String>,
    universe: Option<UniverseSummary>,
    risk: Option<RiskSummary>,
}

fn extract_spec_summary(spec: &Value) -> SpecSummary {
    let Some(obj) = spec.as_object() else {
        return SpecSummary::default();
    };
    let universe = obj
        .get("universe")
        .and_then(Value::as_object)
        .map(|u| UniverseSummary {
            asset_class: obj_scalar(u, "asset_class"),
            symbols: u
                .get("symbols")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(scalar_display).collect())
                .unwrap_or_default(),
        });
    let risk = obj
        .get("risk")
        .and_then(Value::as_object)
        .map(|r| RiskSummary {
            max_positions: obj_scalar(r, "max_positions"),
            max_gross_exposure: obj_scalar(r, "max_gross_exposure"),
            daily_loss_kill_pct: obj_scalar(r, "daily_loss_kill_pct"),
            max_drawdown_kill_pct: obj_scalar(r, "max_drawdown_kill_pct"),
        });
    SpecSummary {
        spec_version: obj_scalar(obj, "spec_version"),
        kind: obj_scalar(obj, "kind"),
        name: obj_scalar(obj, "name"),
        universe,
        risk,
    }
}

/// One readable line per part of a signal-based spec (gap #38): what it
/// enters on, how it exits, how big, how often, and when. Pure, so it is
/// tested; every field is optional because specs differ by version and kind.
pub(crate) fn spec_detail_lines(spec: &Value) -> Vec<(&'static str, String)> {
    let pct = |v: Option<&Value>| v.and_then(Value::as_f64).map(|f| format!("{f}%"));
    let mut out = Vec::new();
    if let Some(side) = spec.get("side").and_then(Value::as_str) {
        out.push(("Side", crate::components::ui::humanize(side)));
    }
    if let Some(entry) = spec.get("entry") {
        let signals = spec
            .get("signals")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        let rule = match entry.get("rule").and_then(Value::as_str) {
            Some("all_signals") => format!("All of {signals} signal(s)"),
            Some("any_signal") => format!("Any of {signals} signal(s)"),
            _ => format!("{signals} signal(s)"),
        };
        let order = entry
            .get("order_type")
            .and_then(Value::as_str)
            .map(|o| format!(", {o} order"))
            .unwrap_or_default();
        out.push(("Entry", format!("{rule}{order}")));
    }
    if let Some(exit) = spec.get("exit") {
        let mut parts = Vec::new();
        if let Some(sl) = pct(exit.get("stop_loss_pct")) {
            parts.push(format!("stop {sl}"));
        }
        if let Some(tp) = pct(exit.get("take_profit_pct")) {
            parts.push(format!("target {tp}"));
        }
        if let Some(tr) = pct(exit.get("trailing_stop_pct")) {
            parts.push(format!("trailing {tr}"));
        }
        if let Some(bars) = exit.get("time_stop_bars").and_then(Value::as_u64) {
            parts.push(format!("time stop {bars} bars"));
        }
        // D2: each ATR multiple narrows its leg; the percent above is its bound.
        if let Some(atr) = exit.get("atr") {
            let period = atr.get("period").and_then(Value::as_u64).unwrap_or(14);
            let legs: Vec<String> = [
                ("stop_loss_mult", "stop"),
                ("take_profit_mult", "target"),
                ("trailing_stop_mult", "trailing"),
            ]
            .iter()
            .filter_map(|(key, label)| {
                atr.get(*key)
                    .and_then(Value::as_f64)
                    .map(|m| format!("{label} {m}×"))
            })
            .collect();
            if !legs.is_empty() {
                parts.push(format!("ATR({period}) {} (nearer wins)", legs.join(", ")));
            }
        }
        if !parts.is_empty() {
            out.push(("Exits", parts.join(" · ")));
        }
    }
    if let Some(sizing) = spec.get("sizing") {
        let line = match sizing.get("method").and_then(Value::as_str) {
            Some("fixed_fraction") => {
                pct(sizing.get("position_pct")).map(|p| format!("{p} of equity per position"))
            }
            Some("vol_target") => Some(format!(
                "Volatility target {}/yr, at most {} of equity",
                pct(sizing.get("annual_vol_target_pct")).unwrap_or_else(|| DASH.to_string()),
                pct(sizing.get("max_position_pct")).unwrap_or_else(|| DASH.to_string()),
            )),
            _ => None,
        };
        if let Some(line) = line {
            out.push(("Sizing", line));
        }
    }
    if let Some(sched) = spec.get("schedule") {
        if let Some(tf) = sched.get("timeframe").and_then(scalar_display) {
            out.push(("Timeframe", tf));
        }
        // `schedule.sessions` applies to a static US-equity universe only
        // (`contracts::spec::AnySpec::equity_sessions`); crypto and screen
        // universes ignore it, and crypto trades every bar, 24/7.
        match universe_asset_class(spec) {
            Some("us_equity") => {
                let sessions = sched
                    .get("sessions")
                    .and_then(Value::as_str)
                    .unwrap_or("regular");
                out.push((
                    "Sessions",
                    if sessions == "extended" {
                        "Extended: 04:00–20:00 ET, pre-market and after-hours included".to_string()
                    } else {
                        "Regular hours only".to_string()
                    },
                ));
            }
            Some("crypto") => out.push(("Sessions", "24/7: crypto has no session".to_string())),
            _ => {}
        }
    }
    if let Some(notes) = spec.get("notes").and_then(Value::as_str) {
        if !notes.trim().is_empty() {
            out.push(("Notes", notes.trim().to_string()));
        }
    }
    out
}

/// A STATIC universe's `asset_class` (`us_equity` / `crypto`), if any. A
/// screen universe carries `asset_class` too, but it is not session-gated
/// (`AnySpec::equity_sessions` returns `None` for it), so it reads as none.
fn universe_asset_class(spec: &Value) -> Option<&str> {
    let universe = spec.get("universe")?;
    if universe.get("screen").is_some() || !universe.get("symbols").is_some_and(Value::is_array) {
        return None;
    }
    universe.get("asset_class").and_then(Value::as_str)
}

/// Whether a spec trades outside regular hours (gap #39). US equities only:
/// crypto ignores `schedule.sessions`.
pub(crate) fn is_extended_session(spec: &Value) -> bool {
    universe_asset_class(spec) == Some("us_equity")
        && spec.pointer("/schedule/sessions").and_then(Value::as_str) == Some("extended")
}

/// Pretty-prints `spec` for the raw-JSON collapsible dump. **Renders keys in
/// alphabetical order, not wire order** — see the module doc's "Known parity
/// break" paragraph for why (`serde_json::Map` is `BTreeMap`-backed without
/// the `preserve_order` feature, which is deliberately not enabled). No key
/// or value is dropped or altered, only reordered; pinned by
/// [`spec_json_pretty_alphabetizes_top_level_keys`] below so this can't
/// silently change (e.g. by someone enabling `preserve_order` without
/// reading the reasoning) without a test noticing.
fn spec_json_pretty(spec: &Value) -> String {
    serde_json::to_string_pretty(spec).unwrap_or_default()
}

/// The headline status chip: **which version's status this is** (F-BL5).
///
/// The chip used to render `status_label(versions.first())` bare, and that is a
/// contradiction waiting to be read: `GET /strategies?status=…` filters
/// per-`(id, version)`, so a strategy at v3 Rejected / v2 Approved shows an
/// **Approved** row on `/factory?status=approved` which links to a page chipped
/// **Rejected**. Two true statements about two different versions, rendered as
/// though they were about the same thing, with no version displayed anywhere to
/// explain it — and `spec_version=0.2` in the headline right below actively
/// invites misreading it as the strategy's version.
///
/// Naming the version on the chip is the whole fix for the *contradiction*.
/// Showing an older version's spec is a different feature (a version selector,
/// F-BL2) and is still deferred.
pub(crate) fn status_chip(versions: &[StrategyRow]) -> Option<String> {
    versions
        .first()
        .map(|v| format!("v{} {}", v.version, status_label(v.status)))
}

/// The note that appears when the strategy's versions do **not** all share a
/// status — i.e. exactly when `/factory` can show a row whose badge differs
/// from this page's chip.
///
/// Says so outright rather than leaving the operator to reconcile two screens.
/// `None` when every version agrees, so the common case stays quiet.
pub(crate) fn mixed_status_note(versions: &[StrategyRow]) -> Option<String> {
    let newest = versions.first()?;
    let differing: Vec<String> = versions
        .iter()
        .skip(1)
        .filter(|v| v.status != newest.status)
        .map(|v| format!("v{} {}", v.version, status_label(v.status)))
        .collect();
    if differing.is_empty() {
        return None;
    }
    Some(format!(
        "Other versions of this strategy have a different status: {}. The \
         Strategy Factory list filters by version, so a row there can show a \
         status that differs from the one above — both are correct, about \
         different versions.",
        differing.join(", ")
    ))
}

/// The spec's first display line: `spec_version=… · kind=… · name`, with
/// `kind` and `name` appended only when present — exact port of React's
/// `spec_version={spec.spec_version ?? "—"}{spec.kind ? ...}{spec.name ?
/// ...}` (`StrategyDetail.tsx`).
fn spec_headline(summary: &SpecSummary) -> String {
    let mut out = format!("spec_version={}", or_dash(&summary.spec_version));
    if let Some(kind) = &summary.kind {
        out.push_str(" · kind=");
        out.push_str(kind);
    }
    if let Some(name) = &summary.name {
        out.push_str(" · ");
        out.push_str(name);
    }
    out
}

/// `universe: {asset_class} — {symbols joined by ", "}` — exact port of
/// React's universe line.
fn universe_line(u: &UniverseSummary) -> String {
    format!(
        "universe: {} — {}",
        or_dash(&u.asset_class),
        u.symbols.join(", ")
    )
}

/// `risk: max_positions=… max_gross_exposure=… daily_loss_kill_pct=…
/// max_drawdown_kill_pct=…` — exact port of React's risk line.
fn risk_line(r: &RiskSummary) -> String {
    format!(
        "risk: max_positions={} max_gross_exposure={} daily_loss_kill_pct={} max_drawdown_kill_pct={}",
        or_dash(&r.max_positions),
        or_dash(&r.max_gross_exposure),
        or_dash(&r.daily_loss_kill_pct),
        or_dash(&r.max_drawdown_kill_pct),
    )
}

/// `sharpe=… · max_drawdown_pct=… · total_return_pct=… · num_trades=…` —
/// exact port of React's `PromotionEntry` backtest line. Every metric is a
/// decimal string and renders verbatim (CLAUDE.md #4); `num_trades` is the
/// one real number, formatted as a plain integer, never a float.
fn backtest_line(bt: &BacktestSummary) -> String {
    let num_trades = bt.num_trades.map(|n| n.to_string());
    format!(
        "sharpe={} · max_drawdown_pct={} · total_return_pct={} · num_trades={}",
        or_dash(&bt.sharpe),
        or_dash(&bt.max_drawdown_pct),
        or_dash(&bt.total_return_pct),
        or_dash(&num_trades),
    )
}

/// A `BacktestSummary`-shaped block of a promotion `report` under `key` —
/// `None` when the key is absent or does not match the shape, never a panic.
fn backtest_at(report: &Value, key: &str) -> Option<BacktestSummary> {
    report
        .as_object()
        .and_then(|o| o.get(key))
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
}

/// A violations array of a promotion `report` under `key` — `[]` when the
/// key is absent or is not itself a JSON array, never a panic.
fn violations_at(report: &Value, key: &str) -> Vec<Value> {
    report
        .as_object()
        .and_then(|o| o.get(key))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// The `backtest` block of a promotion `report`, decoded for display —
/// **this platform's own measurement**. Absent when core-api ran no backtest
/// of its own: it *removes* the field rather than leaving the submitter's
/// number in it (`http.rs`'s `move_unverified_backtest_aside`), so a missing
/// line here means "not verified", never "no backtest exists".
fn extract_backtest(report: &Value) -> Option<BacktestSummary> {
    backtest_at(report, "backtest")
}

/// The `violations` array of a promotion `report` — **core-api's own**,
/// which replaced whatever the submitter sent.
fn extract_violations(report: &Value) -> Vec<Value> {
    violations_at(report, "violations")
}

/// The submitter's own backtest block, preserved under `claimed_backtest`
/// when core-api overwrote or removed `backtest`.
///
/// `F-13`. Same shape, different provenance — and the provenance is the
/// whole point, so it is never rendered without a label saying whose number
/// it is. See [`claimed_backtest_line`].
fn extract_claimed_backtest(report: &Value) -> Option<BacktestSummary> {
    backtest_at(report, "claimed_backtest")
}

/// The submitter's own violations, preserved under `claimed_violations`
/// when core-api replaced `violations` with its own.
///
/// `F-13`. This is the record of *what the agent asserted*, and CLAUDE.md's
/// "never trust model-stated numbers" rule is only auditable while it can be
/// read beside our recompute — a `StatedNeqRecomputed` the submitter itself
/// reported lives here and nowhere else on this screen.
fn extract_claimed_violations(report: &Value) -> Vec<Value> {
    violations_at(report, "claimed_violations")
}

/// Whether the submitter's claimed violations are worth a second list.
///
/// Not when they are empty, and not when they are byte-identical to the
/// authoritative array — core-api leaves the claim in place on the one path
/// where it evaluated nothing itself, and rendering the same list twice under
/// two headings invents a disagreement that does not exist.
fn claim_adds_anything(authoritative: &[Value], claimed: &[Value]) -> bool {
    !claimed.is_empty() && claimed != authoritative
}

/// The submitter's backtest, rendered with its provenance attached.
///
/// The two cases are genuinely different news: with a verified line above,
/// this is a second opinion measured over the submitter's own window; with
/// no verified line, it is the *only* number on the row and nothing on this
/// platform has stood behind it.
fn claimed_backtest_line(bt: &BacktestSummary, has_verified: bool) -> String {
    let note = if has_verified {
        "claimed by the submitter, measured over its own window"
    } else {
        "claimed by the submitter — this platform could not verify it"
    };
    format!("{} · {note}", backtest_line(bt))
}

/// One violation's display text, split into a primary line (always shown)
/// and an optional secondary comparison line — exact port of React's
/// `ViolationItem` (`StrategyDetail.tsx`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ViolationLine {
    primary: String,
    secondary: Option<String>,
}

fn as_str_field(detail: &Map<String, Value>, key: &str) -> Option<String> {
    match detail.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    }
}

/// Formats one violation `Value` for display. Decoding goes through
/// `violation_kind`/`violation_detail` only (never re-derived) — every
/// violation produces a `ViolationLine`, including one whose `kind` this
/// module has never seen, and including a malformed (non-object, or
/// keyless) violation value, which falls back to `violation_kind`'s own
/// stable fallback rather than panicking or being dropped.
///
/// `metric` renders only when the wire value is a JSON string. `stated`
/// and `recomputed` render any JSON scalar: Decimal fields arrive as
/// strings, but `TooFewTrades { recomputed: u32 }` arrives as a number, and
/// React's string-only `asString` dropped it (a departure from the port,
/// 2026-10-08). `recomputed` also renders the literal text `"none"` when
/// the wire value is JSON `null`, which is distinct from the key being
/// absent.
fn format_violation(v: &Value) -> ViolationLine {
    let kind = violation_kind(v);
    let detail = violation_detail(v);
    let metric = as_str_field(&detail, "metric");
    // `scalar_display`, not `as_str_field`: Decimal fields arrive as JSON
    // strings but `TooFewTrades { recomputed: u32 }` arrives as a number
    // (`crates/promotion/src/check.rs`), and dropping it rendered
    // "recomputed=—" beside a real trade count.
    let stated = detail.get("stated").and_then(scalar_display);
    let recomputed = if detail.get("recomputed") == Some(&Value::Null) {
        Some("none".to_string())
    } else {
        detail.get("recomputed").and_then(scalar_display)
    };

    let primary = match &metric {
        Some(m) => format!("{kind} — {m}"),
        None => kind,
    };
    // Gap #40: the gate's own threshold rides in the detail as `min`,
    // `ceiling` or `cap`; without it "recomputed=0.8" says nothing about how
    // far off the line it was. `enforce: false` means the gate only warned.
    let limit = ["min", "ceiling", "cap"].iter().find_map(|k| {
        detail
            .get(*k)
            .and_then(scalar_display)
            .map(|v| format!("{k}={v}"))
    });
    let advisory = detail.get("enforce") == Some(&Value::Bool(false));
    let secondary = if stated.is_some() || recomputed.is_some() || limit.is_some() {
        let mut line = format!(
            "stated={}  recomputed={}",
            stated.as_deref().unwrap_or(DASH),
            recomputed.as_deref().unwrap_or(DASH),
        );
        if let Some(l) = limit {
            line.push_str(&format!("  {l}"));
        }
        if advisory {
            line.push_str("  (not enforced)");
        }
        Some(line)
    } else {
        None
    };
    ViolationLine { primary, secondary }
}

/// What one of this screen's two content areas renders below its heading.
/// Same three-way, mutually-exclusive shape as `screens::factory`'s own
/// `FetchOutcome` (see that type's doc for the B4-BL6 bug it guards
/// against), applied here to two independent sources instead of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchOutcome {
    Loading,
    Failed,
    Ready,
}

fn fetch_outcome(loading: bool, failed: bool) -> FetchOutcome {
    if loading {
        FetchOutcome::Loading
    } else if failed {
        FetchOutcome::Failed
    } else {
        FetchOutcome::Ready
    }
}

#[component]
pub fn StrategyDetail(id: String) -> Element {
    let strategy_id = id.clone();
    let strategy_res = use_resource(move || {
        let id = strategy_id.clone();
        async move { api::strategy(id).await }
    });

    let promotions_id = id.clone();
    let promotions_res = use_resource(move || {
        let id = promotions_id.clone();
        async move { api::strategy_promotions(id).await }
    });

    let strategy_loading = strategy_res().is_none();
    let strategy_failed = strategy_res().is_some_and(|r| r.is_err());
    let versions = strategy_res().and_then(|r| r.ok()).unwrap_or_default();
    let strategy_outcome = fetch_outcome(strategy_loading, strategy_failed);
    let listed_versions: Vec<i32> = versions.iter().map(|v| v.version).collect();

    let promotions_loading = promotions_res().is_none();
    let promotions_failed = promotions_res().is_some_and(|r| r.is_err());
    let promotions = promotions_res().and_then(|r| r.ok()).unwrap_or_default();
    let promotions_outcome = fetch_outcome(promotions_loading, promotions_failed);

    // R-BL7. The ROLE, not `capabilities.admin_available` -- see
    // `may_change_activation`. Activation is independent of the submission arm,
    // and conflating the two hid the control on a disarmed deployment.
    let user_res = use_resource(crate::api::current_user);
    let role = user_res().and_then(|r| r.ok()).flatten().map(|u| u.role);
    let admin = may_change_activation(role.as_deref());

    let latest_status_label = status_chip(&versions);
    let mixed_status = mixed_status_note(&versions);
    // R-BL2: `approved` is a registry verdict, not a deployment.
    //
    // The reason CHANGED with R-BL5, and this note changed with it. It used to
    // say no strategy could trade at all, because bot-runtime read
    // `STRATEGY_SPEC_PATH` and never touched the registry. That bridge now
    // exists: bot-runtime boots whatever version an admin has ACTIVATED. So
    // approval is still not execution, but what is missing is a deliberate
    // administrative activation rather than the absence of any mechanism.
    //
    // Shown only on `Approved`, which is the one status an operator would
    // reasonably misread as "it is running".
    let approved = versions
        .first()
        .is_some_and(|v| matches!(v.status, StrategyStatus::Approved));

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-6xl p-6",
                div { class: "mb-4 flex items-center gap-3",
                    h1 { class: "text-2xl font-bold tracking-tight text-slate-900", "{id}" }
                    if let Some(label) = latest_status_label {
                        span {
                            class: crate::components::ui::chip_class(
                                versions.first().map(|v| crate::factory::types::status_tone(v.status)).unwrap_or(crate::components::ui::Tone::Neutral),
                            ),
                            "{label}"
                        }
                    }
                    Link {
                        to: Route::StrategyFactory {},
                        class: "ml-auto text-sm text-brand-strong hover:underline",
                        "← Strategy Factory"
                    }
                    // F-BL4: no in-page "Dashboard" link here. `NavHeader`
                    // already renders both destinations, and its labels are
                    // the authoritative ones — a second link labelled
                    // "Dashboard" pointing at `Route::Leaderboard` collided
                    // with NavHeader's own "Leaderboard", so one viewport
                    // showed two "Dashboard" links going to different routes.
                    // The list screen (`factory.rs`) already relies on
                    // NavHeader alone; this matches it.
                }

                // F-BL5: only when the versions actually disagree, so the
                // common case stays quiet.
                if let Some(note) = mixed_status.clone() {
                    p {
                        class: "mb-4 rounded-md bg-amber-50 p-3 text-xs text-amber-900",
                        role: "note",
                        "{note}"
                    }
                }

                if approved {
                    p {
                        class: "mb-4 rounded-md bg-slate-100 p-3 text-xs text-slate-600",
                        role: "note",
                        "Approved means this version cleared the promotion gates — not that it is running. \
                         A version only trades once an admin activates it, which is a separate deliberate step."
                    }
                }

                div { class: "mb-4 rounded-xl border border-slate-200 bg-white p-4",
                    h2 { class: "mb-2 text-sm font-semibold text-slate-700", "Spec" }
                    match strategy_outcome {
                        FetchOutcome::Loading => rsx! {
                            div { class: "text-sm text-slate-400", "Loading strategy…" }
                        },
                        FetchOutcome::Failed => rsx! {
                            div {
                                class: "rounded-md bg-amber-50 p-3 text-sm text-amber-900",
                                role: "status",
                                "No such strategy, or it could not be loaded."
                            }
                        },
                        FetchOutcome::Ready => rsx! {
                            ActivationPanel {
                                id: id.clone(),
                                versions: versions.clone(),
                                admin,
                            }
                            div { class: "h-4" }
                            SpecPanel { versions }
                        },
                    }
                }

                if strategy_outcome == FetchOutcome::Ready {
                    VersionPnl { id: id.clone(), versions: listed_versions.clone() }
                }

                div { class: "rounded-xl border border-slate-200 bg-white p-4",
                    h2 { class: "mb-2 text-sm font-semibold text-slate-700", "Promotion history" }
                    match promotions_outcome {
                        FetchOutcome::Loading => rsx! {
                            div { class: "text-sm text-slate-400", "Loading promotion history…" }
                        },
                        FetchOutcome::Failed => rsx! {
                            div {
                                class: "rounded-md bg-amber-50 p-3 text-sm text-amber-900",
                                role: "status",
                                "Could not load promotion history."
                            }
                        },
                        FetchOutcome::Ready => rsx! {
                            PromotionList {
                                promotions,
                                strategy_known: strategy_outcome == FetchOutcome::Ready,
                            }
                        },
                    }
                }
            }
        }
    }
}

/// Whether this session may change what runs (R-BL7).
///
/// **The ROLE, deliberately not `capabilities.admin_available`.** That flag is
/// `submit_enabled && role == "admin"` — it describes the EMERGENCY-CONTROL
/// surface (panic, flatten), which is gated on the submission arm. Activation
/// is not: it lives in the registry router behind `require_admin` and works
/// with the submission arm disarmed.
///
/// Using `admin_available` here hid a working control on a disarmed deployment
/// and told a signed-in admin to "sign in as an admin". Found on the live rig
/// 2026-08-09, with the nav header reading `rbl7admin (admin)` two lines above
/// the message.
pub(crate) fn may_change_activation(role: Option<&str>) -> bool {
    role == Some("admin")
}

/// Whether the Activate control may be OFFERED for `version` (R-BL7).
///
/// Approved only. core-api's guard already refuses anything else with a 409, so
/// this is a convenience, not the boundary — and it is written to agree with
/// that guard rather than to replace it. Offering a control that is guaranteed
/// to 409 trains an operator to expect errors from correct actions.
pub(crate) fn can_activate(row: &StrategyRow, active: Option<i32>) -> bool {
    row.status == StrategyStatus::Approved && active != Some(row.version)
}

/// Whether Deactivate may be offered: only when something is actually active.
pub(crate) fn can_deactivate(active: Option<i32>) -> bool {
    active.is_some()
}

/// What the pointer currently says, in the operator's terms.
///
/// Never renders "not active" while the read is still in flight or failed —
/// `active` is `None` for BOTH "nothing is active" and "we do not know", and
/// those must not collapse. This takes the settled value only; the caller shows
/// a distinct string while unknown.
pub(crate) fn active_line(active: Option<i32>) -> String {
    match active {
        Some(v) => format!("v{v} is active and will be run by bot-runtime."),
        None => "No version is active. Nothing is running for this strategy.".to_string(),
    }
}

/// The confirmation an operator must read before activating.
///
/// Names the consequence in the first clause, because this is the control that
/// starts live trading. A generic "Are you sure?" would be answered reflexively.
pub(crate) fn activate_confirm(id: &str, version: i32, mode: Option<&str>) -> String {
    // The account this deployment trades, said plainly. It used to say "live
    // trading ... real orders" on every host, paper included, which teaches
    // an operator to read past the one prompt that should stop them.
    let account = match mode {
        Some("paper") => {
            "trading on the paper account: bot-runtime will run this version and \
                          place paper orders"
        }
        Some("live") => {
            "LIVE trading with real money: bot-runtime will run this version and \
                         place real orders"
        }
        _ => {
            "trading on an account whose mode could not be confirmed: treat it as live. \
              bot-runtime will run this version and place orders"
        }
    };
    format!("Activate {id} v{version}? This starts {account} on the account.")
}

/// The confirmation for deactivating.
///
/// States what deactivate does NOT do, which is the part that surprises:
/// deactivate stops the strategy deciding, and deliberately leaves any open
/// position in place, still guarded by its broker-held protective order.
pub(crate) fn deactivate_confirm(id: &str, version: i32) -> String {
    format!(
        "Deactivate {id} v{version}? The strategy stops making decisions. Any \
         open position is LEFT OPEN, still protected by its broker-held stop — \
         deactivating does not flatten anything."
    )
}

/// The version whose spec the panel should show (F-BL2).
///
/// `selected` is the operator's choice; `None` — and any value that is not
/// actually present — falls back to the newest version, which is what the panel
/// showed before a selector existed. Falling back rather than rendering nothing
/// matters because the id comes from a form control: a stale or hand-edited
/// value must degrade to the sensible default, not to an empty panel.
pub(crate) fn selected_version(
    versions: &[StrategyRow],
    selected: Option<i32>,
) -> Option<&StrategyRow> {
    match selected {
        Some(v) => versions
            .iter()
            .find(|r| r.version == v)
            .or_else(|| versions.first()),
        None => versions.first(),
    }
}

/// Whether a selector is worth rendering at all. One version needs no control,
/// and a select with a single option is noise that implies a choice exists.
pub(crate) fn shows_version_selector(versions: &[StrategyRow]) -> bool {
    versions.len() > 1
}

/// Activate / Deactivate controls plus the current pointer state (R-BL7).
///
/// Until now `POST .../activate` and `.../deactivate` were reachable only by
/// curl with a session cookie and a CSRF token: `/factory/:id` correctly told
/// the operator a version trades only once an admin activates it, and then
/// offered no way to do that.
///
/// **Hiding a control is convenience, never the boundary.** core-api gates
/// activation on `require_admin` and refuses a non-Approved version with 409.
/// This panel agrees with those rules so it does not offer actions guaranteed
/// to fail, but a non-admin who reaches the endpoint still gets a 403 — the
/// authority is server-side and stays there (principle #1).
#[component]
fn ActivationPanel(id: String, versions: Vec<StrategyRow>, admin: bool) -> Element {
    let pointer_id = id.clone();
    let mut active_res = use_resource(move || {
        let id = pointer_id.clone();
        async move { api::active_version(id).await }
    });

    let csrf = crate::csrf::use_csrf_state();
    let mode = crate::components::capabilities::use_capabilities()()
        .and_then(|r| r.ok())
        .map(|v| v.mode);
    let mut busy = use_signal(|| false);
    let mut notice = use_signal(|| Option::<String>::None);
    // The pending confirmation, if any: (label, is_activate, version).
    let mut pending = use_signal(|| Option::<(String, bool, i32)>::None);

    let settled = active_res().and_then(|r| r.ok());
    let active = settled.as_ref().and_then(|v| v.version);
    // `None` means BOTH "nothing active" and "we do not know" -- never render
    // the reassuring one while the read is unsettled.
    let known = settled.is_some();

    // Captured as owned values BEFORE the closure, so `id` and `csrf` stay
    // usable in the rsx below.
    let run_id = id.clone();
    let run_token = csrf.token().map(str::to_string);
    let mut run = move |is_activate: bool, version: i32| {
        let id = run_id.clone();
        let token = run_token.clone();
        busy.set(true);
        notice.set(None);
        pending.set(None);
        spawn(async move {
            let outcome = if is_activate {
                api::activate_version(id.clone(), version, token).await
            } else {
                api::deactivate_strategy(id.clone(), token).await
            };
            match outcome {
                Ok(api::ActivationOutcome::Ok) => notice.set(None),
                Ok(api::ActivationOutcome::Refused { status, message }) => {
                    notice.set(Some(format!("Refused ({status}): {message}")))
                }
                Ok(api::ActivationOutcome::Unreachable) => notice.set(Some(
                    "Could not reach the server. The change MAY have taken effect — \
                     the state below is re-read; check it before trying again."
                        .to_string(),
                )),
                Err(e) => notice.set(Some(format!("Failed: {e}"))),
            }
            // Re-read in every branch, including the failures. The pointer is
            // the authority; what this screen believed a moment ago is not.
            active_res.restart();
            busy.set(false);
        });
    };

    rsx! {
        div { class: "rounded-xl border border-slate-200 bg-white p-4",
            h2 { class: "mb-2 text-sm font-semibold text-slate-800", "Execution" }
            p { class: "text-sm text-slate-700",
                if known { "{active_line(active)}" } else { "Checking what is active…" }
            }
            if let Some(v) = active {
                BotLive { id: id.clone(), version: v }
            }
            // Whether or not a version is active: a deactivated bot's
            // rejections are still worth seeing (gap #10).
            StrategyRejections { id: id.clone() }
            if !admin {
                p { class: "mt-2 text-xs text-slate-500",
                    "Activation is admin-only. Sign in as an admin to change what runs."
                }
            }
            if admin && known {
                div { class: "mt-3 flex flex-wrap items-center gap-2",
                    for row in versions.iter().filter(|r| can_activate(r, active)) {
                        button {
                            key: "{row.version}",
                            r#type: "button",
                            disabled: busy() || csrf.is_pending(),
                            class: crate::components::ui::BTN_PRIMARY,
                            onclick: {
                                let v = row.version;
                                let label = activate_confirm(&id, v, mode.as_deref());
                                move |_| pending.set(Some((label.clone(), true, v)))
                            },
                            "Activate v{row.version}"
                        }
                    }
                    if can_deactivate(active) {
                        button {
                            r#type: "button",
                            disabled: busy() || csrf.is_pending(),
                            class: crate::components::ui::BTN_SECONDARY,
                            onclick: {
                                let v = active.unwrap_or_default();
                                let label = deactivate_confirm(&id, v);
                                move |_| pending.set(Some((label.clone(), false, v)))
                            },
                            "Deactivate"
                        }
                    }
                }
            }
            // Two-step, like the order ticket's review-then-confirm. This is the
            // control that starts live trading, so the consequence is stated in
            // the prompt rather than left to a generic "Are you sure?", which
            // gets answered reflexively.
            if let Some((label, is_activate, version)) = pending() {
                div { class: "mt-3 rounded border border-amber-300 bg-amber-50 p-3", role: "alertdialog",
                    p { class: "text-sm text-amber-900", "{label}" }
                    div { class: "mt-2 flex gap-2",
                        button {
                            r#type: "button",
                            class: "rounded bg-amber-700 px-3 py-1 text-sm font-medium text-white hover:bg-amber-800",
                            onclick: move |_| run(is_activate, version),
                            if is_activate { "Yes, activate" } else { "Yes, deactivate" }
                        }
                        button {
                            r#type: "button",
                            class: "rounded border border-slate-300 px-3 py-1 text-sm text-slate-700",
                            onclick: move |_| pending.set(None),
                            "Cancel"
                        }
                    }
                }
            }
            if let Some(n) = notice() {
                p { class: "mt-2 text-sm text-red-800", role: "alert", "{n}" }
            }
        }
    }
}

/// What the active version is doing right now (gaps #30 and #32): whether
/// its kill switch has latched, and the orders it has resting at the broker.
///
/// A halted bot keeps its heartbeat, so the drift alarm stays quiet and the
/// panel above used to say "vN is active and will be run" over a strategy that
/// had stopped trading. Risk-state is the only place a halt shows up.
/// The count line for a strategy's risk rejections.
pub fn rejection_count_line(total: i64) -> String {
    match total {
        0 => "No order from this strategy has been rejected by risk.".to_string(),
        1 => "1 order rejected by risk.".to_string(),
        n => format!("{n} orders rejected by risk."),
    }
}

/// How often the per-version P&L card re-reads core-api. A fill moves it;
/// nothing else does.
const VERSION_PNL_REFRESH_MS: u32 = 60_000;

/// One line of the "Realized P&L by version" card's table (gap #34).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PnlRowLabel {
    Version(i32),
    /// Orders sent without a recorded version. Never shown as v1.
    Unrecorded,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PnlRow {
    pub label: PnlRowLabel,
    /// The wire figure, or `None` when this version closed no lot.
    pub realized_pnl: Option<String>,
    /// A figure for a version the registry's list does not show. Still shown:
    /// money is never dropped from the table.
    pub unlisted: bool,
}

/// The card's rows, plus how many listed versions closed nothing and are left
/// out of the table.
///
/// Every bucket core-api returned is a row. The newest listed version also
/// gets a row when it has no figure, so the latest version is never missing
/// from the comparison. That is the newest REGISTERED version, which is not
/// necessarily the active one (the Execution panel above says which runs).
/// Recorded versions sort newest first, and the
/// unrecorded bucket sorts last.
pub(crate) fn version_pnl_rows(listed: &[i32], view: &StrategyPnlView) -> (Vec<PnlRow>, usize) {
    let mut rows: Vec<PnlRow> = view
        .by_version
        .iter()
        .map(|b| PnlRow {
            label: match b.version {
                Some(v) => PnlRowLabel::Version(v),
                None => PnlRowLabel::Unrecorded,
            },
            realized_pnl: Some(b.realized_pnl.clone()),
            unlisted: b.version.is_some_and(|v| !listed.contains(&v)),
        })
        .collect();
    let has_bucket = |v: i32| view.by_version.iter().any(|b| b.version == Some(v));
    let newest = listed.iter().copied().max();
    if let Some(n) = newest.filter(|n| !has_bucket(*n)) {
        rows.push(PnlRow {
            label: PnlRowLabel::Version(n),
            realized_pnl: None,
            unlisted: false,
        });
    }
    rows.sort_by_key(|r| match r.label {
        PnlRowLabel::Version(v) => (false, std::cmp::Reverse(v)),
        PnlRowLabel::Unrecorded => (true, std::cmp::Reverse(i32::MIN)),
    });
    let mut quiet: Vec<i32> = listed
        .iter()
        .copied()
        .filter(|v| Some(*v) != newest && !has_bucket(*v))
        .collect();
    quiet.sort_unstable();
    quiet.dedup();
    (rows, quiet.len())
}

/// The card's footnotes, in the order they render.
pub(crate) fn version_pnl_footnotes(view: &StrategyPnlView) -> Vec<String> {
    let mut out = Vec::new();
    if view.handovers > 0 {
        let s = if view.handovers == 1 { "" } else { "s" };
        out.push(format!(
            "{} version handover{s} re-based this strategy's open positions at a mark price.",
            view.handovers
        ));
    }
    out.push("Account-level costs that carry no symbol are not allocated to any strategy.".into());
    if view.filled_orders_not_counted > 0 {
        let n = view.filled_orders_not_counted;
        let (s, verb) = if n == 1 { ("", "has") } else { ("s", "have") };
        out.push(format!(
            "{n} order{s} on this account {verb} a fill with no fill price, so no realized figure counts {it}. \
             A later close on the same instrument can be credited to the wrong version or strategy, or to none.",
            it = if n == 1 { "it" } else { "them" }
        ));
    }
    out
}

const UNRECORDED_TITLE: &str = "Orders sent without a recorded version: a bot run from a spec file, or orders from before versions were recorded. Never counted as v1.";

/// Realized P&L per version (gap #34). Tagged with the id it was read for, as
/// [`StrategyRejections`] is.
#[component]
fn VersionPnl(id: String, versions: Vec<i32>) -> Element {
    let tick = crate::components::ui::use_tick(VERSION_PNL_REFRESH_MS);
    let rid = id.clone();
    let res = use_resource(use_reactive!(|(rid,)| async move {
        let _ = tick();
        let out = api::strategy_pnl(rid.clone()).await;
        (rid, out)
    }));
    let state = res()
        .filter(|(for_id, _)| *for_id == id)
        .map(|(_, r)| r.map_err(|e| e.to_string()));
    rsx! {
        VersionPnlBody { state, versions }
    }
}

/// What [`VersionPnl`] renders for each state of its read. Split out so every
/// state can be rendered in a test.
#[component]
pub(crate) fn VersionPnlBody(
    state: Option<Result<StrategyPnlView, String>>,
    versions: Vec<i32>,
) -> Element {
    use crate::components::account_panel::{money_from_wire, tone_from_wire};
    use crate::components::ui::{Chip, Tone, CARD};
    rsx! {
        section { class: "mb-4 {CARD} p-4", aria_label: "Realized P&L by version",
            div { class: "mb-2 flex flex-wrap items-center gap-2",
                h2 { class: "text-sm font-semibold text-slate-700", "Realized P&L by version" }
                Chip {
                    tone: Tone::Warn,
                    label: "ATTRIBUTED".to_string(),
                    title: Some("Attribution figures, not the broker's cash.".to_string()),
                }
            }
            match state {
                None => rsx! {
                    p { class: "text-sm text-slate-400", role: "status", "Loading realized P&L…" }
                },
                Some(Err(_)) => rsx! {
                    p { class: "rounded-md bg-amber-50 p-3 text-sm text-amber-900", role: "alert",
                        "Could not load realized P&L."
                    }
                },
                Some(Ok(view)) => {
                    let (rows, quiet) = version_pnl_rows(&versions, &view);
                    let has_figures = rows.iter().any(|r| r.realized_pnl.is_some());
                    let notes = version_pnl_footnotes(&view);
                    let total = view.realized_pnl_total.clone();
                    rsx! {
                        p { class: "mb-2 text-xs text-slate-500",
                            "Attributed, not cash. Each closed lot is credited to the version that opened it, and a version handover re-bases open positions at a mark price that moved no money, so these figures will not tie to the broker's realized P&L. The all-versions total is the leaderboard's figure."
                        }
                        if !has_figures {
                            p { class: "text-sm text-slate-600", "No closed trades attributed to any version yet." }
                        } else {
                            table { class: "w-full max-w-md text-sm",
                                thead {
                                    tr { class: "text-left",
                                        th { class: crate::components::ui::MICRO_LABEL, scope: "col", "Version" }
                                        th { class: "{crate::components::ui::MICRO_LABEL} text-right", scope: "col", "Realized" }
                                    }
                                }
                                tbody {
                                    for (i, r) in rows.iter().enumerate() {
                                        tr { key: "{i}", class: "border-t border-slate-100",
                                            match r.label {
                                                PnlRowLabel::Version(v) => rsx! {
                                                    td { class: "py-1 font-mono text-slate-800",
                                                        "v{v}"
                                                        if r.unlisted {
                                                            span { class: "ml-2 text-xs text-slate-500", "(not in the version list)" }
                                                        }
                                                    }
                                                },
                                                PnlRowLabel::Unrecorded => rsx! {
                                                    td { class: "py-1 text-slate-800", title: UNRECORDED_TITLE,
                                                        "Version unrecorded"
                                                    }
                                                },
                                            }
                                            match r.realized_pnl.as_deref() {
                                                Some(raw) => rsx! {
                                                    td { class: "py-1 text-right font-mono {tone_from_wire(raw)}", "{money_from_wire(raw)}" }
                                                },
                                                None => rsx! {
                                                    td { class: "py-1 text-right text-xs text-slate-500", "None attributed" }
                                                },
                                            }
                                        }
                                    }
                                    tr { class: "border-t border-slate-300",
                                        th { class: "py-1 text-left font-semibold text-slate-800", scope: "row", "All versions" }
                                        td { class: "py-1 text-right font-mono font-semibold {tone_from_wire(&total)}",
                                            "{money_from_wire(&total)}"
                                        }
                                    }
                                }
                            }
                        }
                        if quiet > 0 {
                            p { class: "mt-1 text-xs text-slate-500",
                                if quiet == 1 {
                                    "1 older version has no attributed closed trades."
                                } else {
                                    "{quiet} older versions have no attributed closed trades."
                                }
                            }
                        }
                        ul { class: "mt-2 space-y-0.5 text-xs text-slate-500",
                            for (i, n) in notes.iter().enumerate() {
                                li { key: "{i}", "{n}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// This strategy's risk rejections, all versions, newest five (gap #10).
/// Tagged with the id it was read for, like `BotLive`'s risk state.
#[component]
fn StrategyRejections(id: String) -> Element {
    let tick = crate::components::ui::use_tick(crate::screens::trading::RISK_REJECTIONS_REFRESH_MS);
    let rid = id.clone();
    let res = use_resource(use_reactive!(|(rid,)| async move {
        let _ = tick();
        let out = api::order_rejections(Some(rid.clone()), 5).await;
        (rid, out)
    }));
    let now = res().filter(|(for_id, _)| *for_id == id).map(|(_, r)| r);
    rsx! {
        div { class: "mt-3 border-t border-slate-200 pt-3",
            div { class: "mb-1 flex flex-wrap items-baseline gap-2",
                h3 { class: "text-sm font-semibold text-slate-800", "Rejected by risk" }
                span { class: crate::components::ui::MICRO_LABEL, "orders naming this strategy · all versions" }
            }
            match now {
                None => rsx! { p { class: "text-sm text-slate-500", "Loading…" } },
                Some(Err(_)) => rsx! {
                    p { class: "text-sm text-red-700", role: "alert",
                        "Could not read this strategy's risk rejections."
                    }
                },
                Some(Ok(l)) => rsx! {
                    p { class: "text-sm text-slate-700", "{rejection_count_line(l.total)}" }
                    p { class: "text-xs text-slate-500",
                        "Entries only: the bot's exits go through the close route, which carries no strategy, so a refused exit is in the blotter's Rejected by risk tab as \"No strategy\". Bot entries over the overnight-gap budget or queued for the next open are refused before they are recorded and are not counted."
                    }
                    if !l.rejections.is_empty() {
                        ul { class: "mt-1 space-y-1 text-[13px]",
                            for r in l.rejections.iter() {
                                li { key: "{r.id}", class: "flex flex-wrap items-center gap-2",
                                    span { class: "font-mono text-xs text-slate-500",
                                        "{crate::components::ui::format_et(r.ts_ns)}"
                                    }
                                    if let Some(v) = r.strategy_version {
                                        span { class: "font-mono text-xs text-slate-600", "v{v}" }
                                    }
                                    span { class: "font-mono font-semibold text-slate-900", "{r.instrument_id}" }
                                    if let Some(side) = r.side.as_deref() {
                                        span { class: crate::components::ui::chip_class(crate::components::ui::side_tone(side)), "{side}" }
                                    }
                                    for (i, v) in r.violations.iter().enumerate() {
                                        span {
                                            key: "{i}",
                                            class: crate::components::ui::chip_class(crate::components::ui::Tone::Bad),
                                            title: "{v.message}",
                                            "{crate::components::ui::humanize(&v.code)}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
            }
        }
    }
}

#[component]
fn BotLive(id: String, version: i32) -> Element {
    let tick = crate::components::ui::use_tick(30_000);
    let rid = id.clone();
    let risk = use_resource(use_reactive!(|(version,)| {
        let id = rid.clone();
        async move {
            let _ = tick();
            // Tagged with the version it was read for: a resource keeps its
            // last value while it refetches, so right after activating v4 the
            // value is still v3's, and must not be shown under "v4".
            (version, api::strategy_risk_state(id, version).await)
        }
    }));
    let wid = id.clone();
    let mut working = use_resource(move || {
        let id = wid.clone();
        async move {
            let _ = tick();
            api::strategy_working_orders(id).await
        }
    });
    let csrf = crate::csrf::use_csrf_state();
    let mut armed = use_signal(|| Option::<String>::None);
    let mut busy = use_signal(|| false);
    let mut note = use_signal(|| Option::<(bool, String)>::None);

    let cancel_id = id.clone();
    let token = csrf.token().map(str::to_string);
    let cancel = move |coid: String| {
        // Synchronous: a second click before the re-render must not send a
        // second cancel.
        if busy() {
            return;
        }
        let id = cancel_id.clone();
        let token = token.clone();
        busy.set(true);
        spawn(async move {
            let line = match api::cancel_strategy_working_order(id, coid, token).await {
                Ok(api::WorkingCancelOutcome::Cancelled) => (false, "Order cancelled.".to_string()),
                Ok(api::WorkingCancelOutcome::AlreadyGone) => {
                    (false, "The broker no longer held that order.".to_string())
                }
                Ok(api::WorkingCancelOutcome::NotThisStrategys) => (
                    true,
                    "Refused: that order is not attributed to this strategy.".to_string(),
                ),
                Ok(api::WorkingCancelOutcome::Failed { status }) => {
                    (true, format!("The cancel failed ({status})."))
                }
                Ok(api::WorkingCancelOutcome::Unreachable) | Err(_) => (
                    true,
                    "Could not reach the server. The cancel may or may not have landed."
                        .to_string(),
                ),
            };
            note.set(Some(line));
            busy.set(false);
            armed.set(None);
            working.restart();
        });
    };

    rsx! {
        div { class: "mt-3 flex flex-col gap-3",
            match risk().filter(|(v, _)| *v == version).map(|(_, r)| r) {
                None => rsx! { p { class: "text-xs text-slate-500", "Checking the kill switch…" } },
                Some(Err(_)) => rsx! {
                    p { class: "rounded-lg bg-amber-50 p-2 text-xs text-amber-900", role: "status",
                        "Could not read whether this version's kill switch has latched. Do not assume it is trading."
                    }
                },
                Some(Ok(rs)) => match rs.halted_at_ns {
                    Some(at) => rsx! {
                        div { class: "rounded-xl border-2 border-red-700 bg-white p-3", role: "alert",
                            div { class: "flex flex-wrap items-center gap-2",
                                span { class: crate::components::ui::chip_class(crate::components::ui::Tone::Alarm), "Halted" }
                                strong { class: "text-sm text-slate-900", "v{version} stopped trading at {crate::components::ui::format_et(at)}" }
                            }
                            p { class: "mt-1 text-[13px] text-slate-700",
                                "{rs.halt_reason.clone().unwrap_or_else(|| \"No reason was recorded.\".to_string())} \
                                 The heartbeat keeps beating, so the drift alarm stays quiet. Activating another version clears the halt."
                            }
                        }
                    },
                    None => rsx! {
                        p { class: "text-xs text-slate-500",
                            span { class: crate::components::ui::chip_class(crate::components::ui::Tone::Info), "Not halted" }
                            if let Some(peak) = rs.peak_equity.clone() {
                                " Drawdown is measured from an account-wide equity peak of {peak}."
                            }
                        }
                    },
                },
            }

            div { class: "rounded-lg border border-slate-200",
                div { class: "flex items-center gap-2 border-b border-slate-200 px-3 py-2",
                    h3 { class: "text-sm font-semibold text-slate-800", "Working orders at the broker" }
                    span { class: crate::components::ui::MICRO_LABEL, "this strategy only" }
                }
                if let Some((is_err, line)) = note() {
                    p { class: if is_err { "border-b border-red-200 bg-red-50 px-3 py-1.5 text-xs text-red-800" } else { "border-b border-emerald-200 bg-emerald-50 px-3 py-1.5 text-xs text-emerald-800" },
                        role: if is_err { "alert" } else { "status" },
                        "{line}"
                    }
                }
                match working() {
                    None => rsx! { p { class: "px-3 py-2 text-xs text-slate-500", "Loading…" } },
                    Some(Err(_)) => rsx! {
                        p { class: "px-3 py-2 text-xs text-amber-900", role: "status",
                            "Could not read this strategy's working orders (trading may be disarmed here)."
                        }
                    },
                    Some(Ok(rows)) if rows.is_empty() => rsx! {
                        p { class: "px-3 py-2 text-xs text-slate-500", "Nothing resting. Protective legs are broker-minted and not listed here." }
                    },
                    Some(Ok(rows)) => rsx! {
                        table { class: "min-w-full text-left text-[13px]",
                            tbody { class: "divide-y divide-slate-200",
                                for o in rows.iter() {
                                    {
                                        let coid = o.client_order_id.clone();
                                        let coid_arm = coid.clone();
                                        let is_armed = armed().as_deref() == Some(coid.as_str());
                                        let mut go = cancel.clone();
                                        rsx! {
                                            tr { key: "{coid}",
                                                td { class: "whitespace-nowrap px-3 py-2 font-mono text-xs text-slate-500", "{crate::components::ui::format_et(o.submitted_ns)}" }
                                                th { class: "px-2 py-2 font-mono font-semibold", scope: "row", "{o.instrument_id}" }
                                                td { class: "px-2 py-2",
                                                    span { class: crate::components::ui::chip_class(crate::components::ui::side_tone(&o.side)), "{o.side}" }
                                                }
                                                td { class: "px-2 py-2",
                                                    span { class: crate::components::ui::chip_class(crate::components::ui::order_status_tone(&o.status)), "{crate::components::ui::humanize(&o.status)}" }
                                                }
                                                td { class: "whitespace-nowrap px-3 py-1.5 text-right",
                                                    if is_armed {
                                                        button {
                                                            r#type: "button",
                                                            class: crate::components::ui::BTN_DANGER_OUTLINE,
                                                            disabled: busy() || csrf.is_pending(),
                                                            onclick: move |_| go(coid.clone()),
                                                            if busy() { "Cancelling…" } else { "Confirm cancel" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "ml-2 {crate::components::ui::BTN_ROW}",
                                                            onclick: move |_| armed.set(None),
                                                            "Keep"
                                                        }
                                                    } else {
                                                        button {
                                                            r#type: "button",
                                                            class: crate::components::ui::BTN_ROW,
                                                            "aria-label": "Cancel this strategy's {o.side} order on {o.instrument_id}",
                                                            onclick: move |_| {
                                                                note.set(None);
                                                                armed.set(Some(coid_arm.clone()));
                                                            },
                                                            "Cancel…"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },
                }
            }
        }
    }
}

#[component]
fn SpecPanel(versions: Vec<StrategyRow>) -> Element {
    // F-BL2. Every version was already fetched and held in memory; only the
    // newest was ever rendered. `None` means "newest", so the default is
    // exactly the prior behaviour.
    let mut chosen = use_signal(|| Option::<i32>::None);

    let Some(shown) = selected_version(&versions, chosen()) else {
        return rsx! {
            div { class: "text-sm text-slate-500", "No versions found." }
        };
    };
    let summary = extract_spec_summary(&shown.spec);
    let details = spec_detail_lines(&shown.spec);
    let extended = is_extended_session(&shown.spec);
    let headline = spec_headline(&summary);
    let raw = spec_json_pretty(&shown.spec);
    let shown_version = shown.version;
    let shown_status = status_label(shown.status);
    let options: Vec<(i32, String)> = versions
        .iter()
        .map(|r| {
            (
                r.version,
                format!("v{} {}", r.version, status_label(r.status)),
            )
        })
        .collect();

    rsx! {
        div {
            if shows_version_selector(&versions) {
                div { class: "mb-3 flex items-center gap-2",
                    label {
                        class: "text-xs font-medium text-slate-500",
                        r#for: "spec-version",
                        "Version"
                    }
                    select {
                        id: "spec-version",
                        class: "rounded border border-slate-300 px-2 py-1 text-sm",
                        onchange: move |e| {
                            chosen.set(e.value().parse::<i32>().ok());
                        },
                        for (v , label) in options.iter() {
                            option {
                                key: "{v}",
                                value: "{v}",
                                selected: *v == shown_version,
                                "{label}"
                            }
                        }
                    }
                    // Names what is on screen, so the spec below can never be
                    // read as the strategy's current state when an older
                    // version is selected.
                    span { class: "text-xs text-slate-500", "showing v{shown_version} ({shown_status})" }
                }
            }
            div { class: "flex flex-wrap items-center gap-2",
                p { class: "text-sm font-medium text-slate-900", "{headline}" }
                if extended {
                    span {
                        class: crate::components::ui::chip_class(crate::components::ui::Tone::Warn),
                        title: "Trades pre-market and after-hours, where only limit orders are accepted",
                        "Extended hours"
                    }
                }
            }
            if let Some(u) = &summary.universe {
                p { class: "text-sm text-slate-700", "{universe_line(u)}" }
            }
            if !details.is_empty() {
                dl { class: "mt-2 grid grid-cols-[7rem_minmax(0,1fr)] gap-x-3 gap-y-1.5 text-[13px]",
                    for (k , v) in details.iter() {
                        div { key: "{k}", class: "contents",
                            dt { class: "text-slate-500", "{k}" }
                            dd { class: "text-slate-800", "{v}" }
                        }
                    }
                }
            }
            if let Some(r) = &summary.risk {
                p { class: "mt-2 text-sm text-slate-700", "{risk_line(r)}" }
            }
            details { class: "mt-3",
                summary { class: "cursor-pointer text-sm text-brand-strong", "Raw spec JSON" }
                pre {
                    class: "mt-2 overflow-x-auto rounded bg-slate-50 p-3 text-xs text-slate-700",
                    "{raw}"
                }
            }
        }
    }
}

#[component]
fn PromotionList(promotions: Vec<PromotionRow>, strategy_known: bool) -> Element {
    if promotions.is_empty() {
        // F-BL3. `GET /strategies/{id}/promotions` answers `[]` for an unknown
        // id **by design** (`strategy_registry/http.rs::list_promotions`), so
        // an empty list is truthful either way and this is not the B4-BL6
        // "we couldn't ask looks like there is nothing" shape. The defect was
        // purely the copy: "No promotion attempts **yet**" asserts the
        // strategy exists and is merely un-promoted, which directly
        // contradicts the "No such strategy" banner rendered right above it
        // when the strategy fetch failed.
        return rsx! {
            div { class: "text-sm text-slate-500",
                if strategy_known {
                    "No promotion attempts yet."
                } else {
                    "No promotion history to show."
                }
            }
        };
    }
    rsx! {
        div { class: "divide-y divide-slate-100",
            for p in promotions.iter() {
                PromotionEntry { key: "{p.promotion_id}", promotion: p.clone() }
            }
        }
    }
}

/// Tailwind classes for a verdict chip, matching the codebase's existing
/// emerald/red success-failure palette (see `screens::admin_panic`,
/// `components::order_ticket`).
fn verdict_class(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Pass => "bg-emerald-100 text-emerald-800",
        Verdict::Fail => "bg-red-100 text-red-800",
    }
}

fn verdict_label(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Pass => "Pass",
        Verdict::Fail => "Fail",
    }
}

#[component]
fn PromotionEntry(promotion: PromotionRow) -> Element {
    let backtest = extract_backtest(&promotion.report);
    let violations = extract_violations(&promotion.report);
    // `F-13`. Both claim fields were written for audit from the day core-api
    // started overwriting the authoritative ones, and nothing outside
    // `http.rs` had ever read either — so the stated-vs-recomputed comparison
    // the "never trust model-stated numbers" rule turns on was in the jsonb
    // and on no screen.
    let claimed_backtest = extract_claimed_backtest(&promotion.report);
    let claimed_violations = extract_claimed_violations(&promotion.report);
    let show_claimed_violations = claim_adds_anything(&violations, &claimed_violations);
    let promotion_id = promotion.promotion_id;

    rsx! {
        div { class: "py-3 first:pt-0",
            div { class: "mb-1 flex items-center gap-2",
                span {
                    class: "rounded-full px-2 py-0.5 text-xs font-semibold {verdict_class(promotion.verdict)}",
                    "{verdict_label(promotion.verdict)}"
                }
                // F-BL5. The registry is versioned — `PRIMARY KEY (id, version)`
                // — and promotion rows are recorded against a specific
                // `(id, version)`, but this list spans every version of the id.
                // Without this label two `Pass` entries are indistinguishable,
                // and the screen that exists to explain a strategy's history
                // silently drops the axis that history is recorded along.
                span {
                    class: "rounded-full bg-slate-100 px-2 py-0.5 text-xs font-medium text-slate-600",
                    "v{promotion.version}"
                }
                span { class: "text-xs text-slate-500", "{promotion.created_at}" }
                // Gap #40: which spec this verdict judged. Two attempts with the
                // same fingerprint judged the same spec; a different one means
                // the spec changed between them.
                if let Some(fp) = promotion.report.get("spec_fingerprint").and_then(Value::as_str) {
                    span { class: "font-mono text-[11px] text-slate-500", title: "Spec fingerprint {fp}",
                        "spec {fp.chars().take(8).collect::<String>()}"
                    }
                }
            }
            if let Some(sig) = promotion.report.pointer("/spec_summary/signals").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                p { class: "font-mono text-xs text-slate-500", "{sig}" }
            }
            if let Some(bt) = &backtest {
                p { class: "text-sm text-slate-700", "{backtest_line(bt)}" }
            }
            if let Some(bt) = &claimed_backtest {
                p {
                    class: "text-xs text-slate-400",
                    "{claimed_backtest_line(bt, backtest.is_some())}"
                }
            }
            if !violations.is_empty() {
                ul { class: "mt-1 space-y-1",
                    for (i , v) in violations.iter().enumerate() {
                        {
                            let line = format_violation(v);
                            rsx! {
                                li {
                                    key: "{promotion_id}-{i}",
                                    class: "text-xs text-slate-600",
                                    span { "{line.primary}" }
                                    if let Some(secondary) = &line.secondary {
                                        span { class: "block text-slate-400", "{secondary}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if show_claimed_violations {
                p {
                    class: "mt-1 text-xs font-medium text-slate-400",
                    "Submitter claimed:"
                }
                ul { class: "space-y-1",
                    for (i , v) in claimed_violations.iter().enumerate() {
                        {
                            let line = format_violation(v);
                            rsx! {
                                li {
                                    // Never the same key as the authoritative
                                    // list above: two lists in one row, one
                                    // index space.
                                    key: "{promotion_id}-claimed-{i}",
                                    class: "text-xs text-slate-400",
                                    span { "{line.primary}" }
                                    if let Some(secondary) = &line.secondary {
                                        span { class: "block text-slate-400", "{secondary}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    fn version_row(version: i32, status: StrategyStatus) -> StrategyRow {
        StrategyRow {
            id: "mean-revert".into(),
            version,
            spec: serde_json::json!({}),
            status,
            created_at: "2026-08-02T00:00:00Z".into(),
        }
    }

    /// The defect the live rig surfaced. `capabilities.admin_available` is
    /// `submit_enabled && admin` -- it describes the EMERGENCY-CONTROL surface,
    /// which is gated on the submission arm. Activation is not: it works with
    /// trading disarmed, as proven by curl against a running core-api on
    /// 2026-08-09. Keying the control off `admin_available` hid a working
    /// control and told a signed-in admin to "sign in as an admin".
    #[test]
    fn activation_rights_come_from_the_role_not_the_submission_arm() {
        assert!(may_change_activation(Some("admin")));
        assert!(!may_change_activation(Some("operator")));
        assert!(!may_change_activation(Some("service")));
        // Unknown/still-loading fails closed.
        assert!(!may_change_activation(None));
    }

    /// R-BL7. Approved only — core-api's guard 409s anything else, and
    /// offering a control guaranteed to fail trains an operator to expect
    /// errors from correct actions.
    #[test]
    fn activate_is_offered_only_for_an_approved_version() {
        assert!(can_activate(
            &version_row(2, StrategyStatus::Approved),
            None
        ));
        assert!(!can_activate(
            &version_row(2, StrategyStatus::Candidate),
            None
        ));
        assert!(!can_activate(
            &version_row(2, StrategyStatus::Rejected),
            None
        ));
    }

    /// Activating what is already active is a no-op dressed as an action.
    #[test]
    fn activate_is_not_offered_for_the_version_already_active() {
        let row = version_row(2, StrategyStatus::Approved);
        assert!(!can_activate(&row, Some(2)));
        assert!(
            can_activate(&row, Some(1)),
            "a DIFFERENT active version still allows switching"
        );
    }

    #[test]
    fn deactivate_is_offered_only_when_something_is_active() {
        assert!(can_deactivate(Some(3)));
        assert!(!can_deactivate(None));
    }

    /// The activate confirmation must name the consequence, not ask a generic
    /// question -- this is the control that starts live trading.
    #[test]
    fn the_activate_confirmation_names_the_account_it_trades() {
        let live = activate_confirm("btc-reversion-v1", 3, Some("live"));
        assert!(live.contains("btc-reversion-v1"), "{live}");
        assert!(live.contains("v3"), "{live}");
        assert!(live.contains("LIVE trading"), "{live}");
        assert!(live.contains("real orders"), "{live}");
        let paper = activate_confirm("btc-reversion-v1", 3, Some("paper"));
        assert!(paper.contains("paper account"), "{paper}");
        assert!(!paper.contains("real money"), "{paper}");
        let unknown = activate_confirm("btc-reversion-v1", 3, None);
        assert!(unknown.contains("treat it as live"), "{unknown}");
    }

    #[test]
    fn spec_detail_lines_read_like_sentences() {
        let spec = serde_json::json!({
            "side": "long",
            "signals": [{"type": "rsi"}, {"type": "ema_cross"}],
            "entry": {"rule": "all_signals", "order_type": "market"},
            "exit": {"stop_loss_pct": 2.5, "take_profit_pct": 4.0},
            "sizing": {"method": "fixed_fraction", "position_pct": 2.5},
            "universe": {"asset_class": "us_equity", "symbols": ["SPY.US"]},
            "schedule": {"evaluate": "on_bar_close", "timeframe": "5m", "sessions": "extended"},
            "notes": "Fade the gap."
        });
        let lines = spec_detail_lines(&spec);
        let get = |k: &str| lines.iter().find(|(l, _)| *l == k).map(|(_, v)| v.clone());
        assert_eq!(
            get("Entry").as_deref(),
            Some("All of 2 signal(s), market order")
        );
        assert_eq!(get("Exits").as_deref(), Some("stop 2.5% · target 4%"));
        assert_eq!(
            get("Sizing").as_deref(),
            Some("2.5% of equity per position")
        );
        assert!(get("Sessions").unwrap().starts_with("Extended"));
        assert_eq!(get("Notes").as_deref(), Some("Fade the gap."));
        assert!(is_extended_session(&spec));
        assert!(!is_extended_session(&serde_json::json!({"schedule": {}})));
    }

    #[test]
    fn atr_exits_read_beside_their_percent_bounds() {
        let spec = serde_json::json!({
            "exit": {
                "stop_loss_pct": 4.0,
                "take_profit_pct": 10.0,
                "atr": {"period": 14, "stop_loss_mult": 1.5, "take_profit_mult": 3.0}
            }
        });
        let lines = spec_detail_lines(&spec);
        let exits = lines
            .iter()
            .find(|(l, _)| *l == "Exits")
            .map(|(_, v)| v.as_str());
        assert_eq!(
            exits,
            Some("stop 4% · target 10% · ATR(14) stop 1.5×, target 3× (nearer wins)")
        );
    }

    #[test]
    fn a_screen_universe_is_not_session_gated() {
        // Second-round review: a us_equity SCREEN universe carries
        // asset_class but runs as Session::Any.
        let spec = serde_json::json!({
            "universe": {"asset_class": "us_equity", "screen": {"min_price": 5}},
            "schedule": {"evaluate": "on_bar_close", "timeframe": "1h", "sessions": "extended"}
        });
        assert!(spec_detail_lines(&spec)
            .iter()
            .all(|(l, _)| *l != "Sessions"));
        assert!(!is_extended_session(&spec));
    }

    #[test]
    fn a_crypto_spec_is_never_labelled_regular_hours() {
        // Bug review, 2026-10-08: crypto ignores `schedule.sessions` and trades
        // every bar, 24/7; it used to read "Regular hours only".
        let spec = serde_json::json!({
            "universe": {"asset_class": "crypto", "symbols": ["BTC-USD.X"]},
            "schedule": {"evaluate": "on_bar_close", "timeframe": "1h", "sessions": "extended"}
        });
        let lines = spec_detail_lines(&spec);
        let sessions = lines
            .iter()
            .find(|(l, _)| *l == "Sessions")
            .map(|(_, v)| v.as_str());
        assert_eq!(sessions, Some("24/7: crypto has no session"));
        assert!(!is_extended_session(&spec));
    }

    #[test]
    fn violations_carry_the_gate_threshold() {
        // The real, externally tagged wire shape (`promotion::check::Violation`).
        let v = serde_json::json!({
            "SharpeBelowMin": {"recomputed": "0.8", "min": "1.0", "enforce": false}
        });
        let line = format_violation(&v);
        assert_eq!(line.primary, "SharpeBelowMin");
        let secondary = line.secondary.expect("a detail line");
        assert!(secondary.contains("recomputed=0.8"), "{secondary}");
        assert!(secondary.contains("min=1.0"), "{secondary}");
        assert!(secondary.contains("not enforced"), "{secondary}");
    }

    #[test]
    fn a_numeric_trade_count_is_shown_not_dashed() {
        // Bug review, 2026-10-08: TooFewTrades' u32 `recomputed` is a JSON
        // number and used to render as "recomputed=—".
        let v = serde_json::json!({
            "TooFewTrades": {"recomputed": 6, "min": 10, "enforce": true}
        });
        let secondary = format_violation(&v).secondary.expect("a detail line");
        assert_eq!(secondary, "stated=—  recomputed=6  min=10");
    }

    /// The deactivate confirmation must say what it does NOT do. Leaving the
    /// position open is the part that surprises, and an operator who expects a
    /// flatten and does not get one is left holding risk they think they closed.
    #[test]
    fn the_deactivate_confirmation_says_the_position_is_left_open() {
        let c = deactivate_confirm("btc-reversion-v1", 3);
        assert!(c.contains("LEFT OPEN"), "{c}");
        assert!(c.contains("does not flatten"), "{c}");
    }

    #[test]
    fn the_active_line_distinguishes_active_from_nothing_active() {
        assert!(active_line(Some(2)).contains("v2 is active"));
        assert!(active_line(None).contains("Nothing is running"));
    }

    /// F-BL2. Every version was already fetched and held in memory; only the
    /// newest was ever rendered, so an operator asking "what did v2 look like?"
    /// could not answer it from this screen.
    #[test]
    fn an_older_version_can_be_selected() {
        let versions = vec![
            version_row(3, StrategyStatus::Rejected),
            version_row(2, StrategyStatus::Approved),
            version_row(1, StrategyStatus::Candidate),
        ];
        assert_eq!(selected_version(&versions, Some(2)).unwrap().version, 2);
        assert_eq!(selected_version(&versions, Some(1)).unwrap().version, 1);
    }

    /// No selection means the newest — exactly what the panel showed before a
    /// selector existed, so the default is unchanged behaviour.
    #[test]
    fn no_selection_shows_the_newest_version() {
        let versions = vec![
            version_row(3, StrategyStatus::Rejected),
            version_row(2, StrategyStatus::Approved),
        ];
        assert_eq!(selected_version(&versions, None).unwrap().version, 3);
    }

    /// A value that is not present must degrade to the newest, never to an
    /// empty panel. The id arrives from a form control, so a stale or
    /// hand-edited value has to land somewhere sensible.
    #[test]
    fn an_unknown_selection_falls_back_to_the_newest() {
        let versions = vec![
            version_row(3, StrategyStatus::Rejected),
            version_row(2, StrategyStatus::Approved),
        ];
        assert_eq!(selected_version(&versions, Some(99)).unwrap().version, 3);
    }

    #[test]
    fn an_empty_version_list_selects_nothing() {
        assert!(selected_version(&[], None).is_none());
        assert!(selected_version(&[], Some(1)).is_none());
    }

    /// A select with one option implies a choice that does not exist.
    #[test]
    fn the_selector_is_hidden_when_there_is_only_one_version() {
        assert!(!shows_version_selector(&[version_row(
            1,
            StrategyStatus::Approved
        )]));
        assert!(!shows_version_selector(&[]));
        assert!(shows_version_selector(&[
            version_row(2, StrategyStatus::Approved),
            version_row(1, StrategyStatus::Candidate),
        ]));
    }

    /// **F-BL5.** The chip names the version it describes. Without that, an
    /// `Approved` row on `/factory?status=approved` linking to a page chipped
    /// `Rejected` is two true statements rendered as a contradiction.
    #[test]
    fn the_status_chip_names_the_version_it_describes() {
        let chip = status_chip(&[
            version_row(3, StrategyStatus::Rejected),
            version_row(2, StrategyStatus::Approved),
        ])
        .expect("a chip");
        assert!(chip.contains("v3"), "{chip}");
        assert!(chip.contains("Rejected"), "{chip}");
        assert!(
            !chip.contains("v2"),
            "the chip is about ONE version: {chip}"
        );
    }

    #[test]
    fn no_versions_means_no_chip() {
        assert_eq!(status_chip(&[]), None);
    }

    #[test]
    fn a_mixed_status_strategy_explains_the_disagreement_and_names_the_others() {
        let note = mixed_status_note(&[
            version_row(3, StrategyStatus::Rejected),
            version_row(2, StrategyStatus::Approved),
            version_row(1, StrategyStatus::Approved),
        ])
        .expect("a note");
        assert!(note.contains("v2 Approved"), "{note}");
        assert!(note.contains("v1 Approved"), "{note}");
        assert!(
            note.contains("both are correct"),
            "the note must resolve the contradiction, not just report it: {note}"
        );
    }

    #[test]
    fn agreeing_versions_produce_no_note() {
        // The common case must stay quiet -- a note on every screen is a note
        // nobody reads.
        assert_eq!(
            mixed_status_note(&[
                version_row(2, StrategyStatus::Approved),
                version_row(1, StrategyStatus::Approved),
            ]),
            None
        );
        assert_eq!(mixed_status_note(&[]), None);
        assert_eq!(
            mixed_status_note(&[version_row(1, StrategyStatus::Candidate)]),
            None
        );
    }

    use super::*;

    #[test]
    fn the_rejection_count_line_reads_for_zero_one_and_many() {
        assert_eq!(
            rejection_count_line(0),
            "No order from this strategy has been rejected by risk."
        );
        assert_eq!(rejection_count_line(1), "1 order rejected by risk.");
        assert_eq!(rejection_count_line(12), "12 orders rejected by risk.");
    }
    use serde_json::json;

    // -- extract_spec_summary -------------------------------------------

    /// A full v0.2-shaped spec extracts every field, including nested
    /// universe/risk objects.
    #[test]
    fn extract_spec_summary_reads_every_field_from_a_full_spec() {
        let spec = json!({
            "spec_version": "0.2",
            "id": "sma_cross",
            "name": "SMA Cross",
            "kind": "signal_based",
            "universe": {
                "asset_class": "equity",
                "symbols": ["AAPL.US", "MSFT.US"]
            },
            "risk": {
                "max_positions": 5,
                "max_gross_exposure": 0.5,
                "daily_loss_kill_pct": 2,
                "max_drawdown_kill_pct": 10
            }
        });
        let summary = extract_spec_summary(&spec);
        assert_eq!(summary.spec_version.as_deref(), Some("0.2"));
        assert_eq!(summary.kind.as_deref(), Some("signal_based"));
        assert_eq!(summary.name.as_deref(), Some("SMA Cross"));
        let universe = summary.universe.expect("universe present");
        assert_eq!(universe.asset_class.as_deref(), Some("equity"));
        assert_eq!(universe.symbols, vec!["AAPL.US", "MSFT.US"]);
        let risk = summary.risk.expect("risk present");
        assert_eq!(risk.max_positions.as_deref(), Some("5"));
        assert_eq!(risk.max_gross_exposure.as_deref(), Some("0.5"));
        assert_eq!(risk.daily_loss_kill_pct.as_deref(), Some("2"));
        assert_eq!(risk.max_drawdown_kill_pct.as_deref(), Some("10"));
    }

    /// An empty spec object (`{}`) — the shape a just-created v0.1 spec with
    /// no recognized fields yet might take — extracts to every field
    /// absent, not a panic.
    #[test]
    fn extract_spec_summary_on_an_empty_object_is_all_none() {
        let summary = extract_spec_summary(&json!({}));
        assert_eq!(summary, SpecSummary::default());
    }

    /// `universe`/`risk` absent entirely stay `None` — not `Some` with every
    /// inner field `None` — because the summary lines they gate must not
    /// render at all when the block itself is missing (React's `if
    /// (spec.universe)`/`if (spec.risk)`).
    #[test]
    fn extract_spec_summary_leaves_universe_and_risk_none_when_absent() {
        let summary = extract_spec_summary(&json!({ "spec_version": "0.1" }));
        assert_eq!(summary.spec_version.as_deref(), Some("0.1"));
        assert_eq!(summary.universe, None);
        assert_eq!(summary.risk, None);
    }

    /// A spec `Value` that is not even a JSON object (a future/malformed
    /// shape) must not panic — extraction degrades to the same all-absent
    /// summary as `{}`.
    #[test]
    fn extract_spec_summary_on_a_non_object_value_does_not_panic() {
        for v in [
            json!("not an object"),
            json!(42),
            json!(null),
            json!([1, 2]),
        ] {
            assert_eq!(extract_spec_summary(&v), SpecSummary::default());
        }
    }

    /// A decimal-string risk field (a hypothetical future spec version that
    /// writes risk caps as strings rather than numbers) still renders
    /// verbatim, trailing zero intact — the same guarantee as the backtest
    /// metrics, proven directly against this extraction path too.
    #[test]
    fn extract_spec_summary_preserves_a_decimal_string_risk_field_verbatim() {
        let spec = json!({ "risk": { "max_gross_exposure": "1.50" } });
        let summary = extract_spec_summary(&spec);
        assert_eq!(
            summary.risk.unwrap().max_gross_exposure.as_deref(),
            Some("1.50")
        );
    }

    // -- spec_json_pretty ---------------------------------------------------

    /// Pins the documented parity break directly: a spec written in a
    /// deliberately non-alphabetical wire order (`spec_version` first, `id`
    /// last) renders with its top-level keys alphabetized —
    /// `"id"` before `"name"` before `"spec_version"` in the output text —
    /// because `serde_json::Map` is `BTreeMap`-backed without
    /// `preserve_order`. If someone later enables that feature (workspace-
    /// wide, changing `Map`'s backing type for every crate that touches an
    /// opaque `Value`) without reading the module doc's reasoning against
    /// it, this test starts failing instead of the regression passing
    /// silently.
    #[test]
    fn spec_json_pretty_alphabetizes_top_level_keys() {
        let spec = json!({
            "spec_version": "0.2",
            "name": "SMA Cross",
            "id": "sma_cross"
        });
        let raw = spec_json_pretty(&spec);
        let id_pos = raw.find("\"id\"").expect("id key present");
        let name_pos = raw.find("\"name\"").expect("name key present");
        let spec_version_pos = raw
            .find("\"spec_version\"")
            .expect("spec_version key present");
        assert!(
            id_pos < name_pos && name_pos < spec_version_pos,
            "expected alphabetical key order (id, name, spec_version) in:\n{raw}"
        );
        // No value is lost or altered, only reordered.
        assert!(raw.contains("\"0.2\""));
        assert!(raw.contains("\"SMA Cross\""));
        assert!(raw.contains("\"sma_cross\""));
    }

    // -- spec_headline / universe_line / risk_line -----------------------

    #[test]
    fn spec_headline_shows_dash_for_a_wholly_absent_spec_version() {
        assert_eq!(spec_headline(&SpecSummary::default()), "spec_version=—");
    }

    #[test]
    fn spec_headline_appends_kind_and_name_only_when_present() {
        let summary = SpecSummary {
            spec_version: Some("0.2".to_string()),
            kind: Some("dca".to_string()),
            name: Some("Weekly DCA".to_string()),
            ..Default::default()
        };
        assert_eq!(
            spec_headline(&summary),
            "spec_version=0.2 · kind=dca · Weekly DCA"
        );
    }

    #[test]
    fn universe_line_joins_symbols_and_dashes_a_missing_asset_class() {
        let u = UniverseSummary {
            asset_class: None,
            symbols: vec!["BTC-USD.X".to_string(), "ETH-USD.X".to_string()],
        };
        assert_eq!(universe_line(&u), "universe: — — BTC-USD.X, ETH-USD.X");
    }

    #[test]
    fn risk_line_dashes_every_missing_field_independently() {
        let r = RiskSummary {
            max_positions: Some("5".to_string()),
            max_gross_exposure: None,
            daily_loss_kill_pct: Some("2".to_string()),
            max_drawdown_kill_pct: None,
        };
        assert_eq!(
            risk_line(&r),
            "risk: max_positions=5 max_gross_exposure=— daily_loss_kill_pct=2 max_drawdown_kill_pct=—"
        );
    }

    // -- backtest_line / extract_backtest ---------------------------------

    /// Every metric renders verbatim with its trailing zero intact — the
    /// direct guard against a float round-trip anywhere in this formatting
    /// path (CLAUDE.md #4).
    #[test]
    fn backtest_line_renders_every_metric_verbatim() {
        let bt = BacktestSummary {
            sharpe: Some("2.10".to_string()),
            max_drawdown_pct: Some("-1.50".to_string()),
            total_return_pct: Some("3.00".to_string()),
            num_trades: Some(12),
        };
        assert_eq!(
            backtest_line(&bt),
            "sharpe=2.10 · max_drawdown_pct=-1.50 · total_return_pct=3.00 · num_trades=12"
        );
    }

    #[test]
    fn backtest_line_dashes_every_absent_field() {
        let bt = BacktestSummary {
            sharpe: None,
            max_drawdown_pct: None,
            total_return_pct: None,
            num_trades: None,
        };
        assert_eq!(
            backtest_line(&bt),
            "sharpe=— · max_drawdown_pct=— · total_return_pct=— · num_trades=—"
        );
    }

    #[test]
    fn extract_backtest_reads_the_backtest_object() {
        let report = json!({ "backtest": { "sharpe": "2.10", "num_trades": 12 } });
        let bt = extract_backtest(&report).expect("backtest present");
        assert_eq!(bt.sharpe.as_deref(), Some("2.10"));
        assert_eq!(bt.num_trades, Some(12));
    }

    #[test]
    fn extract_backtest_is_none_when_the_key_is_absent() {
        assert_eq!(extract_backtest(&json!({ "verdict": "Pass" })), None);
    }

    /// A malformed `backtest` value (not an object shaped like
    /// `BacktestSummary`) must not panic — extraction just yields `None`,
    /// same as the key being absent.
    #[test]
    fn extract_backtest_on_a_malformed_value_does_not_panic() {
        assert_eq!(extract_backtest(&json!({ "backtest": "oops" })), None);
        assert_eq!(extract_backtest(&json!("not even an object")), None);
    }

    // -- the submitter's claim (`F-13`) -------------------------------------

    /// The claim fields are read from their OWN keys, never inferred from the
    /// authoritative ones — a report carrying both must yield two distinct
    /// values, or the screen would silently show one number twice.
    #[test]
    fn claimed_and_authoritative_blocks_are_read_from_separate_keys() {
        let report = json!({
            "backtest": { "sharpe": "0.40" },
            "claimed_backtest": { "sharpe": "2.10" },
            "violations": [{ "BacktestUnavailable": { "code": "backtest_unavailable" } }],
            "claimed_violations": [{ "StatedNeqRecomputed": { "metric": "RiskReward" } }],
        });
        assert_eq!(
            extract_backtest(&report).and_then(|b| b.sharpe).as_deref(),
            Some("0.40")
        );
        assert_eq!(
            extract_claimed_backtest(&report)
                .and_then(|b| b.sharpe)
                .as_deref(),
            Some("2.10")
        );
        assert_eq!(
            violation_kind(&extract_violations(&report)[0]),
            "BacktestUnavailable"
        );
        assert_eq!(
            violation_kind(&extract_claimed_violations(&report)[0]),
            "StatedNeqRecomputed"
        );
    }

    /// The shape live rows actually have when core-api could not verify:
    /// `backtest` REMOVED, the submitter's number under `claimed_backtest`.
    /// Before `F-13` this row rendered no backtest line at all.
    #[test]
    fn a_claim_survives_with_no_authoritative_block_beside_it() {
        let report = json!({ "claimed_backtest": { "sharpe": "2.10" } });
        assert_eq!(extract_backtest(&report), None);
        assert!(extract_claimed_backtest(&report).is_some());
    }

    #[test]
    fn claimed_extraction_on_absent_or_malformed_values_does_not_panic() {
        assert_eq!(extract_claimed_backtest(&json!({})), None);
        assert_eq!(
            extract_claimed_backtest(&json!({ "claimed_backtest": 7 })),
            None
        );
        assert_eq!(extract_claimed_violations(&json!({})), Vec::<Value>::new());
        assert_eq!(
            extract_claimed_violations(&json!({ "claimed_violations": "oops" })),
            Vec::<Value>::new()
        );
    }

    /// core-api leaves the submitter's array in `violations` on the one path
    /// where it evaluated nothing itself, so the two arrays can be identical.
    /// Rendering that twice under two headings invents a disagreement.
    #[test]
    fn an_identical_claim_is_not_shown_a_second_time() {
        let v = vec![json!({ "SharpeBelowMin": { "metric": "sharpe" } })];
        assert!(!claim_adds_anything(&v, &v.clone()));
        assert!(!claim_adds_anything(&v, &[]));
        assert!(claim_adds_anything(
            &v,
            &[json!({ "StatedNeqRecomputed": { "metric": "RiskReward" } })]
        ));
        // No authoritative violations at all and a non-empty claim is still a
        // disagreement worth showing, not an empty-vs-empty no-op.
        assert!(claim_adds_anything(&[], &v));
    }

    /// The label is the entire point of rendering a claim, and the two cases
    /// say different things: a second opinion, versus the only number on the
    /// row with nothing standing behind it.
    #[test]
    fn a_claimed_backtest_always_says_whose_number_it_is() {
        let bt = BacktestSummary {
            sharpe: Some("2.10".to_string()),
            max_drawdown_pct: None,
            total_return_pct: None,
            num_trades: None,
        };
        assert!(claimed_backtest_line(&bt, true).contains("sharpe=2.10"));
        assert!(claimed_backtest_line(&bt, true).contains("claimed by the submitter"));
        assert!(claimed_backtest_line(&bt, false).contains("could not verify"));
        assert!(!claimed_backtest_line(&bt, true).contains("could not verify"));
    }

    /// The whole `F-13` fix, through the real component: a promotion whose
    /// stored report carries core-api's verdict AND the submitter's own
    /// `StatedNeqRecomputed` must render both, with the claimed figures
    /// (`2.5` vs `1.37`) visible — that comparison is what "never trust
    /// model-stated numbers" is audited by.
    #[test]
    fn promotion_entry_renders_the_submitters_claim_beside_ours() {
        let report = json!({
            "violations": [{ "BacktestUnavailable": { "code": "backtest_unavailable" } }],
            "claimed_violations": [{
                "StatedNeqRecomputed": {
                    "metric": "RiskReward", "stated": "2.5", "recomputed": "1.37"
                }
            }],
            "claimed_backtest": { "sharpe": "2.10" },
        });
        let html = crate::testing::render(
            PromotionEntry,
            PromotionEntryProps {
                promotion: PromotionRow {
                    promotion_id: 7,
                    id: "mean-revert".into(),
                    version: 3,
                    report,
                    verdict: Verdict::Fail,
                    created_at: "2026-08-22T00:00:00Z".into(),
                },
            },
        );
        assert!(html.contains("BacktestUnavailable"), "{html}");
        assert!(html.contains("Submitter claimed:"), "{html}");
        assert!(html.contains("StatedNeqRecomputed"), "{html}");
        assert!(html.contains("stated=2.5"), "{html}");
        assert!(html.contains("recomputed=1.37"), "{html}");
        // No verified backtest on this row, so the claimed one must carry the
        // stronger of the two labels rather than passing as a measurement.
        assert!(html.contains("could not verify"), "{html}");
    }

    // -- extract_violations -------------------------------------------------

    #[test]
    fn extract_violations_reads_the_violations_array() {
        let report = json!({ "violations": [{ "SomeKind": { "metric": "sharpe" } }] });
        let violations = extract_violations(&report);
        assert_eq!(violations.len(), 1);
    }

    #[test]
    fn extract_violations_is_empty_when_the_key_is_absent_or_not_an_array() {
        assert_eq!(extract_violations(&json!({})), Vec::<Value>::new());
        assert_eq!(
            extract_violations(&json!({ "violations": "oops" })),
            Vec::<Value>::new()
        );
    }

    // -- format_violation ----------------------------------------------------

    /// The full-fidelity case: metric, stated, and recomputed all present as
    /// strings — every one of them must survive into the rendered line
    /// verbatim, including `stated`'s trailing zero.
    #[test]
    fn format_violation_renders_metric_stated_and_recomputed() {
        let v = json!({
            "StatedNeqRecomputed": {
                "metric": "sharpe",
                "stated": "2.10",
                "recomputed": "1.04",
                "enforce": true
            }
        });
        let line = format_violation(&v);
        assert_eq!(line.primary, "StatedNeqRecomputed — sharpe");
        assert_eq!(
            line.secondary.as_deref(),
            Some("stated=2.10  recomputed=1.04")
        );
    }

    /// `recomputed` explicitly JSON `null` (the recomputation genuinely
    /// produced nothing) renders the literal text "none" — distinct from
    /// the key being absent, which dashes instead.
    #[test]
    fn format_violation_renders_none_for_an_explicit_null_recomputed() {
        let v = json!({
            "SomeGate": { "metric": "max_drawdown_pct", "stated": "5.00", "recomputed": null }
        });
        let line = format_violation(&v);
        assert_eq!(
            line.secondary.as_deref(),
            Some("stated=5.00  recomputed=none")
        );
    }

    /// No `metric` field: the primary line falls back to the bare kind, no
    /// dash, no trailing separator.
    #[test]
    fn format_violation_falls_back_to_bare_kind_with_no_metric() {
        let v = json!({ "SomeGate": { "enforce": true } });
        let line = format_violation(&v);
        assert_eq!(line.primary, "SomeGate");
    }

    /// Neither `stated` nor `recomputed` present: the secondary comparison
    /// line is omitted entirely, not rendered with two dashes — matching
    /// React's `hasComparison` gate.
    #[test]
    fn format_violation_omits_secondary_when_neither_stated_nor_recomputed_present() {
        let v = json!({ "SomeGate": { "metric": "sharpe" } });
        let line = format_violation(&v);
        assert_eq!(line.secondary, None);
    }

    /// The load-bearing case: a violation kind this module has never seen
    /// by name must still render — nothing is dropped, truncated, or
    /// summarised, because violations are the entire reason a rejected
    /// strategy is legible to an operator.
    #[test]
    fn format_violation_renders_an_unfamiliar_variant_name_in_full() {
        let v = json!({
            "SomeFutureGateAddedLater": {
                "metric": "brand_new_metric",
                "stated": "9.99",
                "recomputed": "0.01"
            }
        });
        let line = format_violation(&v);
        assert_eq!(line.primary, "SomeFutureGateAddedLater — brand_new_metric");
        assert_eq!(
            line.secondary.as_deref(),
            Some("stated=9.99  recomputed=0.01")
        );
    }

    /// A malformed violation value (not even a JSON object) must not
    /// panic — it renders `violation_kind`'s stable fallback as the primary
    /// line and no secondary line, rather than being dropped from the list.
    #[test]
    fn format_violation_on_a_malformed_value_does_not_panic_and_still_renders() {
        let line = format_violation(&json!("not an object"));
        assert_eq!(line.primary, violation_kind(&json!({})));
        assert_eq!(line.secondary, None);
    }

    // -- fetch_outcome ---------------------------------------------------

    #[test]
    fn fetch_outcome_loading_wins_regardless_of_failed() {
        assert_eq!(fetch_outcome(true, false), FetchOutcome::Loading);
        assert_eq!(fetch_outcome(true, true), FetchOutcome::Loading);
    }

    #[test]
    fn fetch_outcome_a_failed_fetch_never_falls_through_to_ready() {
        assert_eq!(fetch_outcome(false, true), FetchOutcome::Failed);
    }

    #[test]
    fn fetch_outcome_is_ready_only_once_settled_and_successful() {
        assert_eq!(fetch_outcome(false, false), FetchOutcome::Ready);
    }

    // -- verdict_label / verdict_class ------------------------------------

    #[test]
    fn verdict_label_and_class_distinguish_pass_from_fail() {
        assert_eq!(verdict_label(Verdict::Pass), "Pass");
        assert_eq!(verdict_label(Verdict::Fail), "Fail");
        assert_ne!(verdict_class(Verdict::Pass), verdict_class(Verdict::Fail));
    }

    // -- realized P&L by version (gap #34) -------------------------------

    fn pnl_view(rows: &[(Option<i32>, &str)], total: &str) -> StrategyPnlView {
        StrategyPnlView {
            id: "s".into(),
            attributed: true,
            realized_pnl_total: total.into(),
            by_version: rows
                .iter()
                .map(|(v, p)| crate::factory::types::VersionPnlView {
                    version: *v,
                    realized_pnl: (*p).into(),
                })
                .collect(),
            handovers: 0,
            filled_orders_not_counted: 0,
        }
    }

    fn render_pnl(state: Option<Result<StrategyPnlView, String>>, versions: Vec<i32>) -> String {
        crate::testing::render(VersionPnlBody, VersionPnlBodyProps { state, versions })
    }

    #[test]
    fn version_rows_keep_every_bucket_and_add_the_newest_listed_version() {
        let view = pnl_view(
            &[(Some(70), "44.30"), (Some(5), "1"), (None, "-5")],
            "40.30",
        );
        let (rows, quiet) = version_pnl_rows(&[71, 70, 69, 68], &view);
        let labels: Vec<_> = rows
            .iter()
            .map(|r| (r.label.clone(), r.realized_pnl.clone(), r.unlisted))
            .collect();
        assert_eq!(
            labels,
            vec![
                (PnlRowLabel::Version(71), None, false),
                (PnlRowLabel::Version(70), Some("44.30".into()), false),
                (PnlRowLabel::Version(5), Some("1".into()), true),
                (PnlRowLabel::Unrecorded, Some("-5".into()), false),
            ],
            "the newest version shows though it closed nothing; v5 is unlisted but its money stays"
        );
        assert_eq!(
            quiet, 2,
            "v69 and v68 closed nothing and are counted, not listed"
        );
    }

    #[test]
    fn version_rows_never_turn_the_unrecorded_bucket_into_a_version() {
        let view = pnl_view(&[(None, "-5")], "-5");
        let (rows, quiet) = version_pnl_rows(&[1], &view);
        assert_eq!(rows[0].label, PnlRowLabel::Version(1));
        assert_eq!(
            rows[0].realized_pnl, None,
            "v1 closed nothing; the -5 is not v1's"
        );
        assert_eq!(rows[1].label, PnlRowLabel::Unrecorded);
        assert_eq!(quiet, 0);
    }

    #[test]
    fn footnotes_name_handovers_and_uncounted_fills_only_when_present() {
        let mut v = pnl_view(&[], "0");
        assert_eq!(
            version_pnl_footnotes(&v),
            vec![
                "Account-level costs that carry no symbol are not allocated to any strategy."
                    .to_string()
            ]
        );
        v.handovers = 2;
        v.filled_orders_not_counted = 1;
        let notes = version_pnl_footnotes(&v);
        assert!(
            notes[0].starts_with("2 version handovers re-based"),
            "{notes:?}"
        );
        assert!(
            notes[2].starts_with("1 order on this account has a fill with no fill price"),
            "{notes:?}"
        );
        assert!(
            notes[2].contains("credited to the wrong version or strategy"),
            "the footnote says how far the error reaches: {notes:?}"
        );
    }

    #[test]
    fn the_card_renders_its_three_states_distinctly() {
        let loading = render_pnl(None, vec![1]);
        let failed = render_pnl(Some(Err("x".into())), vec![1]);
        let empty = render_pnl(Some(Ok(pnl_view(&[], "0"))), vec![1]);
        assert!(loading.contains("Loading realized P&#38;L…"), "{loading}");
        assert!(
            failed.contains("Could not load realized P&#38;L."),
            "{failed}"
        );
        assert!(failed.contains("role=\"alert\""));
        assert!(
            empty.contains("No closed trades attributed to any version yet."),
            "{empty}"
        );
        for html in [&loading, &failed, &empty] {
            assert!(
                html.contains("ATTRIBUTED"),
                "the label is never missing: {html}"
            );
        }
        assert!(
            !failed.contains("No closed trades") && !failed.contains("None attributed"),
            "a failed read claims nothing"
        );
    }

    #[test]
    fn the_card_labels_figures_attributed_and_never_shows_unrecorded_as_v1() {
        let view = pnl_view(&[(Some(2), "10"), (Some(1), "10"), (None, "-5")], "15");
        let html = render_pnl(Some(Ok(view)), vec![2, 1]);
        assert!(html.contains("ATTRIBUTED"));
        assert!(html.contains("Attributed, not cash."));
        assert!(html.contains("Version unrecorded"));
        assert_eq!(
            html.matches(">v1<").count(),
            1,
            "one v1 row, and it is v1's own: {html}"
        );
        assert!(html.contains("+$10.00"));
        assert!(html.contains("-$5.00"));
        assert!(html.contains("All versions"));
        assert!(html.contains("+$15.00"));
        let unrecorded = html.find("Version unrecorded").unwrap();
        assert!(
            html.find(">v1<").unwrap() < unrecorded,
            "the unrecorded row comes last"
        );
    }
}
