//! The app shell every protected route renders inside (UI review, 2026-10).
//!
//! Replaces the per-screen `NavHeader`: `crate::auth::RequireAuth` wraps its
//! `Outlet` in [`AppShell`], so the shell is mounted once and is NOT
//! remounted by navigating between routes. Its fetches (account equity,
//! strategy drift) therefore run once per page load plus their poll, not once
//! per screen.
//!
//! What it carries, top to bottom:
//! - **Mode strip.** PAPER / LIVE / MODE UNKNOWN, full width, on every page.
//!   The old 12px grey chip at the far right of the nav was the easiest
//!   pixel on the screen to miss. LIVE also frames the whole viewport in red.
//! - **Disarmed banner** and the sign-out error, as before.
//! - **Side rail.** Grouped (Trade, Strategies, Money, Platform, Admin), with
//!   an active state, a drift count on Factory (gap #35) and a health dot on
//!   System (gap #46), polled.
//! - **Top bar.** Who is signed in, Sign out, MFA-bypass badge, theme toggle.
//! - **Account bar.** Equity, today's change, buying power and cash,
//!   account-wide (principle 9), on every screen rather than only
//!   `/dashboard`, with an account-wide alert when the broker reports it
//!   cannot trade (gap #24, `GET /account/summary`).

use dioxus::prelude::*;

use crate::app::Route;
use crate::components::account_panel::{
    change_against, format_money_abs, format_signed_money, format_signed_pct, parse_money,
    tone_class,
};
use crate::components::capabilities;
use crate::components::ui::{chip_class, Tone, MICRO_LABEL};
use crate::csrf::use_csrf_state;

/// Account bar refresh. Equity moves with every tick of an open position, but
/// this is a glance figure, not a quote: 30s keeps it honest without load.
const ACCOUNT_REFRESH_MS: u32 = 30_000;
/// Drift badge refresh. The drift alarm used to be fetched once per visit to
/// `/factory` (gap #35); a minute is well inside its own stale window.
const DRIFT_REFRESH_MS: u32 = 60_000;

/// The strip's words for a mode. Unknown says to treat it as live: claiming
/// paper when that cannot be proven is the one wrong answer (CLAUDE.md #7).
pub fn mode_strip_text(mode: Option<&str>) -> (&'static str, &'static str) {
    match mode {
        Some("paper") => (
            "PAPER",
            "Orders go to the Alpaca paper account. No real money.",
        ),
        Some("live") => (
            "LIVE",
            "Real money. Every order and close affects the live brokerage account.",
        ),
        _ => (
            "MODE UNKNOWN",
            "Could not confirm whether this deployment is paper or live. Treat it as live.",
        ),
    }
}

/// The strip's colours for a mode.
pub fn mode_strip_class(mode: Option<&str>) -> &'static str {
    match mode {
        Some("paper") => "bg-brand-dim text-brand-strong",
        Some("live") => "bg-live text-on-fill",
        _ => "bg-amber-100 text-amber-900",
    }
}

/// The mode word for a submit label: `Paper`, `LIVE`, or `mode unknown`.
pub fn mode_word(mode: Option<&str>) -> &'static str {
    match mode {
        Some("paper") => "Paper",
        Some("live") => "LIVE",
        _ => "mode unknown",
    }
}

#[component]
pub fn AppShell(children: Element) -> Element {
    let caps = capabilities::use_capabilities();
    let view = caps().and_then(|r| r.ok());
    let mode = view.as_ref().map(|v| v.mode.clone());
    let submit_enabled = view.as_ref().map(|v| v.submit_enabled);
    let (word, line) = mode_strip_text(mode.as_deref());
    let live = mode.as_deref() == Some("live");
    let logout_error = use_signal(|| Option::<String>::None);

    rsx! {
        div {
            class: "flex min-h-screen flex-col bg-slate-50 font-sans text-slate-900",
            style: if live { "box-shadow: inset 0 0 0 3px var(--color-live)" } else { "" },
            div {
                class: "flex items-center gap-3 px-6 py-1.5 text-[13px] {mode_strip_class(mode.as_deref())}",
                role: "status",
                span { class: "font-mono font-bold tracking-[0.12em]", "{word}" }
                span { "{line}" }
            }
            if let Some(notice) = capabilities::disarmed_notice(submit_enabled) {
                div {
                    class: "w-full bg-amber-50 px-6 py-2 text-sm text-amber-900",
                    role: "status",
                    "{notice}"
                }
            }
            if let Some(notice) = capabilities::reconcile_off_notice(
                submit_enabled,
                view.as_ref().and_then(|v| v.reconcile_enabled),
            ) {
                div {
                    class: "w-full bg-amber-50 px-6 py-2 text-sm text-amber-900",
                    role: "status",
                    "{notice}"
                }
            }
            if let Some(notice) = capabilities::risk_degraded_notice(view.as_ref()) {
                div {
                    class: if notice.severe { "w-full bg-red-50 px-6 py-2 text-sm text-red-900" } else { "w-full bg-amber-50 px-6 py-2 text-sm text-amber-900" },
                    role: "alert",
                    p { class: "font-semibold", "{capabilities::RISK_NOTICE_HEADLINE}" }
                    ul { class: "list-disc pl-5",
                        for line in notice.lines.iter() {
                            li { key: "{line}", "{line}" }
                        }
                    }
                    if notice.restart {
                        p { class: "text-xs", "{capabilities::RISK_NOTICE_RESTART}" }
                    }
                }
            }
            if let Some(err) = logout_error() {
                div {
                    class: "w-full bg-red-50 px-6 py-2 text-sm text-red-900",
                    role: "alert",
                    "{err}"
                }
            }
            div { class: "flex flex-1 flex-wrap items-stretch",
                SideNav {
                    admin_available: view.as_ref().is_some_and(|v| v.admin_available),
                    submit_enabled,
                }
                div { class: "flex min-w-0 flex-[999_1_560px] flex-col",
                    TopBar {
                        mfa_bypass: capabilities::mfa_bypass_active(view.as_ref()),
                        logout_error,
                    }
                    AccountBar {}
                    {children}
                }
            }
        }
    }
}

const NAV_ITEM: &str = "flex min-h-9 items-center justify-between gap-2 rounded-lg px-2.5 text-sm font-medium text-slate-600 hover:bg-slate-100 hover:text-slate-900";
const NAV_ACTIVE: &str = "!bg-brand-dim !text-brand-strong font-semibold";

#[component]
fn SideNav(admin_available: bool, submit_enabled: Option<bool>) -> Element {
    let tick = crate::components::ui::use_tick(DRIFT_REFRESH_MS);
    let drift = use_resource(move || async move {
        let _ = tick();
        crate::api::strategy_drift().await
    });
    // A failed drift read is not "nothing drifting" (R-BL6): show `?`.
    let drift_badge: Option<(String, Tone, String)> = match drift() {
        Some(Ok(v)) if !v.drifted.is_empty() => Some((
            v.drifted.len().to_string(),
            Tone::Bad,
            crate::components::strategy_drift::drift_headline(v.drifted.len()),
        )),
        Some(Err(_)) => Some((
            "?".to_string(),
            Tone::Warn,
            "Could not check whether active strategies are running".to_string(),
        )),
        _ => None,
    };
    // Gap #1: positions without the broker-held stop they asked for. Not
    // fetched on a disarmed host, where the route does not exist.
    let prot_tick = crate::components::ui::use_tick(60_000);
    let prot = use_resource(use_reactive!(|(submit_enabled,)| async move {
        let _ = prot_tick();
        if submit_enabled == Some(false) {
            return Err(ServerFnError::new("disarmed"));
        }
        crate::api::position_protection(false).await
    }));
    let prot_badge = crate::trading::protection::nav_badge(prot().as_ref(), submit_enabled);
    let sys = crate::components::system_health::use_system_health();
    let (sys_tone, sys_text) = crate::components::system_health::system_dot(sys().as_ref());

    rsx! {
        nav {
            "aria-label": "Main",
            class: "flex flex-[1_1_13rem] flex-col gap-4 border-r border-slate-200 bg-white px-3 py-4 sm:max-w-[13rem]",
            Link { to: Route::Dashboard {}, class: "flex items-center gap-2.5 px-2 text-[15px] font-bold text-slate-900",
                span { class: "inline-flex h-[26px] w-[26px] items-center justify-center rounded-md bg-brand font-mono text-[13px] font-bold text-on-brand", "C" }
                "Capybara"
            }
            NavGroup { label: "Trade",
                Link { to: Route::Trading {}, class: NAV_ITEM, active_class: NAV_ACTIVE,
                    "Trading"
                    if let Some((n, tone, title)) = prot_badge.clone() {
                        span { class: chip_class(tone), title: "{title}", "aria-label": "{title}", "{n}" }
                    }
                }
                Link { to: Route::Scanner {}, class: NAV_ITEM, active_class: NAV_ACTIVE, "Scanner" }
                Link { to: Route::Ideas {}, class: NAV_ITEM, active_class: NAV_ACTIVE, "Ideas" }
                Link { to: Route::Watch {}, class: NAV_ITEM, active_class: NAV_ACTIVE, "Index watch" }
            }
            NavGroup { label: "Strategies",
                Link { to: Route::StrategyFactory {}, class: NAV_ITEM, active_class: NAV_ACTIVE,
                    "Factory"
                    if let Some((n, tone, title)) = drift_badge.clone() {
                        span { class: chip_class(tone), title: "{title}", "aria-label": "{title}", "{n}" }
                    }
                }
                Link { to: Route::Leaderboard {}, class: NAV_ITEM, active_class: NAV_ACTIVE, "Leaderboard" }
            }
            NavGroup { label: "Money",
                Link { to: Route::Dashboard {}, class: NAV_ITEM, active_class: NAV_ACTIVE, "Dashboard" }
                Link { to: Route::NetWorth {}, class: NAV_ITEM, active_class: NAV_ACTIVE, "Net worth" }
            }
            NavGroup { label: "Platform",
                Link { to: Route::SystemHealth {}, class: NAV_ITEM, active_class: NAV_ACTIVE,
                    "System"
                    span {
                        class: "inline-block h-2.5 w-2.5 rounded-full {dot_class(sys_tone)}",
                        title: "{sys_text}",
                        "aria-label": "{sys_text}",
                    }
                }
            }
            // Fails closed, same as `AdminPanic`'s own route-level check.
            if admin_available {
                NavGroup { label: "Admin",
                    Link {
                        to: Route::AdminPanic {},
                        class: "{NAV_ITEM} !text-red-700",
                        active_class: NAV_ACTIVE,
                        "Kill switch"
                    }
                }
            }
        }
    }
}

/// The System dot's fill.
fn dot_class(tone: Tone) -> &'static str {
    match tone {
        Tone::Good => "bg-emerald-500",
        Tone::Warn => "bg-amber-500",
        Tone::Bad | Tone::Alarm => "bg-red-600",
        _ => "bg-slate-400",
    }
}

#[component]
fn NavGroup(label: &'static str, children: Element) -> Element {
    rsx! {
        div { class: "flex flex-col gap-0.5",
            div { class: "px-2.5 pb-1 {MICRO_LABEL}", "{label}" }
            {children}
        }
    }
}

#[component]
fn TopBar(mfa_bypass: bool, logout_error: Signal<Option<String>>) -> Element {
    let user_res = use_resource(crate::api::current_user);
    let user_view = user_res().and_then(|r| r.ok()).flatten();
    // W-BL4: the THREE-state view — Sign out is disabled only while the token
    // is still loading, never when no token exists in this deployment.
    let csrf = use_csrf_state();
    let navigator = use_navigator();
    let mut signing_out = use_signal(|| false);

    let sign_out_csrf = csrf.token().map(str::to_string);
    let on_sign_out = move |_| {
        signing_out.set(true);
        logout_error.set(None);
        let token = sign_out_csrf.clone();
        spawn(async move {
            // Navigate only on a confirmed logout: the cookie is HttpOnly, so a
            // client-side "logout" would leave a live session behind a screen
            // that claims otherwise.
            match crate::api::logout(token).await {
                Ok(true) => {
                    navigator.push(Route::Login {});
                }
                Ok(false) => {
                    signing_out.set(false);
                    logout_error.set(Some(
                        "Sign out was not confirmed by the server — you are still signed in. \
                         Reload the page for a fresh token and try again."
                            .to_string(),
                    ));
                }
                Err(_) => {
                    signing_out.set(false);
                    logout_error.set(Some(
                        "Could not reach the server to sign out. You are still signed in."
                            .to_string(),
                    ));
                }
            }
        });
    };

    rsx! {
        div { class: "flex flex-wrap items-center justify-end gap-x-5 gap-y-2 border-b border-slate-200 bg-white px-6 py-2.5 text-[13px] text-slate-600",
            // Gap #23: first, and pushing the rest right.
            div { class: "mr-auto",
                crate::components::market_session::MarketSessionChip {}
            }
            if mfa_bypass {
                capabilities::MfaBypassBadge {}
            }
            ThemeToggle {}
            if let Some(u) = &user_view {
                span { "{u.username} · {u.role}" }
            }
            button {
                r#type: "button",
                disabled: signing_out() || csrf.is_pending(),
                class: "font-medium text-slate-600 underline-offset-2 hover:text-slate-900 hover:underline disabled:opacity-50",
                onclick: on_sign_out,
                if signing_out() { "Signing out…" } else { "Sign out" }
            }
        }
    }
}

/// System / Light / Dark. The choice lives in `localStorage` and is applied as
/// `<html data-theme>`, which `input.css` honours over the OS preference.
#[component]
fn ThemeToggle() -> Element {
    let mut theme = use_signal(|| "system".to_string());
    use_effect(move || {
        spawn(async move {
            let stored = document::eval(
                "const t = localStorage.getItem('capybara-theme') || 'system';\
                 if (t !== 'system') { document.documentElement.dataset.theme = t; }\
                 return t;",
            )
            .await;
            if let Ok(serde_json::Value::String(t)) = stored {
                theme.set(t);
            }
        });
    });
    let next = match theme().as_str() {
        "system" => "light",
        "light" => "dark",
        _ => "system",
    };
    let label = match theme().as_str() {
        "light" => "Theme: light",
        "dark" => "Theme: dark",
        _ => "Theme: system",
    };
    rsx! {
        button {
            r#type: "button",
            class: "rounded-md border border-slate-300 px-2.5 py-1 text-xs font-medium text-slate-700 hover:bg-slate-100",
            title: "Switch to {next}",
            onclick: move |_| {
                theme.set(next.to_string());
                let js = if next == "system" {
                    "localStorage.removeItem('capybara-theme'); delete document.documentElement.dataset.theme;".to_string()
                } else {
                    format!("localStorage.setItem('capybara-theme', '{next}'); document.documentElement.dataset.theme = '{next}';")
                };
                document::eval(&js);
            },
            "{label}"
        }
    }
}

/// Equity, today's change, buying power and cash, account-wide, on every
/// protected screen.
///
/// `GET /account/summary` lives on core-api's submit router, which is mounted
/// only when the order path is armed: a disarmed host answers 404, and that
/// renders as "unavailable", never as $0.00.
#[component]
fn AccountBar() -> Element {
    let tick = crate::components::ui::use_tick(ACCOUNT_REFRESH_MS);
    // The index watch is equities and funds only: crypto's buying power is
    // noise there (operator review 2026-12-16). Without a router (a test)
    // every figure shows.
    let route_path = try_use_context::<dioxus::router::RouterContext>()
        .map(|r| r.full_route_string())
        .unwrap_or_default();
    let show_crypto = !hides_crypto(&route_path);
    // One broker read per poll, as before: the summary carries equity and
    // last_equity too (gap #24).
    let summary = use_resource(move || async move {
        let _ = tick();
        crate::api::account_summary().await
    });
    let view = match summary() {
        Some(Ok(v)) => Some(v),
        _ => None,
    };
    let figures =
        view.as_ref().and_then(
            |v| match (parse_money(&v.equity), parse_money(&v.last_equity)) {
                (Some(eq), Some(last)) => Some((eq, change_against(eq, last))),
                _ => None,
            },
        );
    let state = match (&figures, summary()) {
        (Some(_), _) => "ready",
        (None, None) => "loading",
        _ => "unavailable",
    };
    // Only from a successful read: an error never claims "not blocked".
    let reasons = view.as_ref().map(blocking_reasons).unwrap_or_default();
    let warnings = view.as_ref().map(account_warnings).unwrap_or_default();
    // Signed: a margin debit is negative cash, and dropping the sign would
    // state the opposite fact.
    let money = |raw: &str| {
        parse_money(raw)
            .map(format_balance)
            .unwrap_or_else(|| "unavailable".to_string())
    };
    let money_class = |raw: &str| {
        if parse_money(raw).is_some_and(|d| d.is_sign_negative() && !d.is_zero()) {
            "font-mono text-[15px] font-semibold text-down"
        } else {
            "font-mono text-[15px] font-semibold text-slate-900"
        }
    };
    rsx! {
        BlockedBanner { reasons }
        AccountWarnings { warnings }
        div {
            role: "region",
            "aria-label": "Account, account-wide",
            class: "flex flex-wrap items-baseline gap-x-7 gap-y-1 border-b border-slate-200 bg-slate-50 px-6 py-2.5 text-[13px] text-slate-600",
            span { class: MICRO_LABEL, "Account · account-wide" }
            if let (Some((eq, change)), Some(v)) = (figures, view.as_ref()) {
                span {
                    "Equity "
                    strong { class: "font-mono text-[15px] font-semibold text-slate-900", "{format_money_abs(eq)}" }
                }
                span {
                    "Today "
                    strong { class: "font-mono text-[15px] font-semibold {tone_class(change.amount)}",
                        "{format_signed_money(change.amount)}"
                        if let Some(p) = change.pct { " ({format_signed_pct(p)})" }
                    }
                }
                span { title: "Alpaca's buying_power: the margin figure, for marginable equities.",
                    "Buying power "
                    strong { class: money_class(&v.buying_power), "{money(&v.buying_power)}" }
                }
                if let Some(nm) = v.non_marginable_buying_power.as_deref().filter(|_| show_crypto) {
                    span { title: "Alpaca's non_marginable_buying_power: what crypto and other non-marginable orders are checked against.",
                        "Non-marginable (crypto) "
                        strong { class: money_class(nm), "{money(nm)}" }
                    }
                }
                span {
                    "Cash "
                    strong { class: money_class(&v.cash), "{money(&v.cash)}" }
                }
                for (tone , label) in account_chips(v) {
                    span { key: "{label}", class: chip_class(tone), "{label}" }
                }
            } else if state == "loading" {
                span { class: "text-slate-500", "Loading account…" }
            } else {
                span { class: chip_class(Tone::Warn), "Account unavailable" }
            }
        }
    }
}

/// Whether the account bar leaves out crypto's buying power on this path:
/// the index watch and its stock pages.
pub fn hides_crypto(path: &str) -> bool {
    path == "/watch" || path.starts_with("/watch/") || path.starts_with("/watch?")
}

/// A balance with its sign and no `+`: `$1,234.50`, `-$12,000.00`.
pub fn format_balance(value: rust_decimal::Decimal) -> String {
    let body = format_money_abs(value);
    if value.is_sign_negative() && !value.round_dp(2).is_zero() {
        format!("-{body}")
    } else {
        body
    }
}

/// Why the broker will refuse every order from this account right now, from
/// a SUCCESSFUL read (gap #24). Only the broker's refusal flags: a status
/// other than ACTIVE is a weaker signal and goes to [`account_warnings`].
/// Empty means the broker reported nothing blocking, not that orders will be
/// accepted.
pub fn blocking_reasons(v: &crate::api::AccountSummaryView) -> Vec<String> {
    let mut out = Vec::new();
    if v.account_blocked {
        out.push("account blocked by the broker".to_string());
    }
    if v.trading_blocked {
        out.push("trading blocked by the broker".to_string());
    }
    if v.trade_suspended_by_user {
        out.push("trading suspended in the account's settings".to_string());
    }
    out
}

/// What the broker reports that may refuse orders, short of a refusal flag:
/// an account status other than ACTIVE, and a crypto status other than
/// ACTIVE (crypto is the platform's preferred verification path, so a whole
/// asset class going dark belongs in the alert, not a chip). Worded "may":
/// nothing here proves every such status refuses.
pub fn account_warnings(v: &crate::api::AccountSummaryView) -> Vec<String> {
    let mut out = Vec::new();
    if v.status != "ACTIVE" {
        out.push(format!(
            "account status is {}: orders may be refused",
            v.status
        ));
    }
    if let Some(cs) = v.crypto_status.as_deref() {
        if cs != "ACTIVE" {
            out.push(format!(
                "crypto status is {cs}: crypto orders may be refused"
            ));
        }
    }
    out
}

/// The small facts beside the figures. PDT data has been omitted by the
/// broker since the 2026 PDT-rule sunset: absent shows nothing, never "not
/// PDT" or "0 day trades".
pub fn account_chips(v: &crate::api::AccountSummaryView) -> Vec<(Tone, String)> {
    let mut out = Vec::new();
    if v.pattern_day_trader == Some(true) {
        out.push((Tone::Warn, "PDT flagged".to_string()));
    }
    if let Some(n) = v.daytrade_count {
        out.push((Tone::Neutral, format!("Day trades (5d) {n}")));
    }
    if v.transfers_blocked {
        out.push((Tone::Neutral, "Transfers blocked".to_string()));
    }
    out
}

/// A full-width alarm when the broker reports the account cannot trade.
/// Information only: the broker still refuses the orders, and the ticket is
/// not gated client-side.
#[component]
pub fn BlockedBanner(reasons: Vec<String>) -> Element {
    if reasons.is_empty() {
        return rsx! {};
    }
    let text = reasons.join("; ");
    rsx! {
        div {
            role: "alert",
            class: "w-full bg-live px-6 py-2 text-sm font-semibold text-on-fill",
            "Broker reports this account cannot trade (account-wide): {text}. Orders will be refused by Alpaca."
        }
    }
}

/// The weaker, "may be refused" signals from [`account_warnings`].
#[component]
pub fn AccountWarnings(warnings: Vec<String>) -> Element {
    if warnings.is_empty() {
        return rsx! {};
    }
    let text = warnings.join("; ");
    rsx! {
        div {
            role: "alert",
            class: "w-full bg-amber-50 px-6 py-2 text-sm font-medium text-amber-900",
            "Broker reports (account-wide): {text}."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crypto_buying_power_is_left_out_on_the_watch_pages_only() {
        assert!(hides_crypto("/watch"));
        assert!(hides_crypto("/watch/NVDA"));
        assert!(!hides_crypto("/dashboard"));
        assert!(!hides_crypto("/watchlist"));
        assert!(!hides_crypto(""));
    }

    fn summary_view() -> crate::api::AccountSummaryView {
        serde_json::from_value(serde_json::json!({
            "status": "ACTIVE", "crypto_status": "ACTIVE", "currency": "USD",
            "equity": "100000", "last_equity": "99000", "cash": "32318.81",
            "buying_power": "64637.62", "regt_buying_power": null,
            "daytrading_buying_power": null, "non_marginable_buying_power": "32318.81",
            "multiplier": "4", "shorting_enabled": true,
            "pattern_day_trader": null, "daytrade_count": null,
            "trading_blocked": false, "account_blocked": false,
            "transfers_blocked": false, "trade_suspended_by_user": false
        }))
        .expect("core-api's shape, nulls included, deserializes")
    }

    #[test]
    fn a_clean_account_has_no_blocking_reason_and_no_pdt_chip() {
        let v = summary_view();
        assert!(blocking_reasons(&v).is_empty());
        assert!(account_chips(&v).is_empty(), "absent PDT shows nothing");
    }

    #[test]
    fn refusal_flags_are_reasons_and_statuses_are_only_warnings() {
        let mut v = summary_view();
        v.account_blocked = true;
        v.trading_blocked = true;
        v.trade_suspended_by_user = true;
        assert_eq!(blocking_reasons(&v).len(), 3);
        assert!(account_warnings(&v).is_empty());

        let mut v = summary_view();
        v.status = "ACCOUNT_UPDATED".into();
        v.crypto_status = Some("INACTIVE".into());
        // A status is not proof of refusal: never in the red banner.
        assert!(blocking_reasons(&v).is_empty());
        let w = account_warnings(&v);
        assert_eq!(w.len(), 2, "{w:?}");
        assert!(w[0].contains("ACCOUNT_UPDATED") && w[0].contains("may be refused"));
        assert!(w[1].contains("crypto orders may be refused"));
        assert!(
            account_chips(&v).is_empty(),
            "crypto status is in the alert, not a chip"
        );
    }

    /// A margin debit is negative cash. Dropping the sign would state the
    /// opposite fact.
    #[test]
    fn a_negative_balance_keeps_its_sign() {
        use rust_decimal::Decimal;
        assert_eq!(format_balance(Decimal::new(-1_200_000, 2)), "-$12,000.00");
        assert_eq!(format_balance(Decimal::new(3_231_881, 2)), "$32,318.81");
        assert_eq!(format_balance(Decimal::ZERO), "$0.00");
        assert_eq!(format_balance(Decimal::new(-1, 3)), "$0.00", "no -$0.00");
    }

    #[test]
    fn the_warning_banner_renders_only_with_warnings() {
        let empty =
            crate::testing::render(AccountWarnings, AccountWarningsProps { warnings: vec![] });
        assert!(!empty.contains("role=\"alert\""), "{empty}");
        let shown = crate::testing::render(
            AccountWarnings,
            AccountWarningsProps {
                warnings: vec!["crypto status is INACTIVE: crypto orders may be refused".into()],
            },
        );
        assert!(shown.contains("account-wide"), "{shown}");
        assert!(shown.contains("crypto orders may be refused"), "{shown}");
    }

    #[test]
    fn the_blocked_banner_renders_only_with_reasons() {
        let empty = crate::testing::render(BlockedBanner, BlockedBannerProps { reasons: vec![] });
        assert!(!empty.contains("role=\"alert\""), "{empty}");
        let shown = crate::testing::render(
            BlockedBanner,
            BlockedBannerProps {
                reasons: vec!["trading blocked by the broker".to_string()],
            },
        );
        assert!(shown.contains("role=\"alert\""), "{shown}");
        assert!(shown.contains("account-wide"), "{shown}");
        assert!(shown.contains("trading blocked by the broker"), "{shown}");
    }

    #[test]
    fn unknown_mode_is_never_presented_as_paper() {
        assert_eq!(mode_strip_text(None).0, "MODE UNKNOWN");
        assert_eq!(mode_strip_text(Some("PAPER")).0, "MODE UNKNOWN");
        assert!(mode_strip_text(None).1.contains("Treat it as live"));
        assert_eq!(mode_word(Some("weird")), "mode unknown");
    }

    #[test]
    fn live_is_red_and_paper_is_not() {
        assert!(mode_strip_class(Some("live")).contains("bg-live"));
        assert!(!mode_strip_class(Some("paper")).contains("live"));
        assert_eq!(mode_word(Some("live")), "LIVE");
        assert_eq!(mode_word(Some("paper")), "Paper");
    }
}
