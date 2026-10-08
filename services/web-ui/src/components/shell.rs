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
//! - **Side rail.** Grouped (Trade, Strategies, Money, Admin), with an active
//!   state and a drift count on Factory, polled (gap #35).
//! - **Top bar.** Who is signed in, Sign out, MFA-bypass badge, theme toggle.
//! - **Account bar.** Equity and today's change, account-wide (principle 9),
//!   on every screen rather than only `/dashboard`.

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
            if let Some(err) = logout_error() {
                div {
                    class: "w-full bg-red-50 px-6 py-2 text-sm text-red-900",
                    role: "alert",
                    "{err}"
                }
            }
            div { class: "flex flex-1 flex-wrap items-stretch",
                SideNav { admin_available: view.as_ref().is_some_and(|v| v.admin_available) }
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
fn SideNav(admin_available: bool) -> Element {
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

    rsx! {
        nav {
            "aria-label": "Main",
            class: "flex flex-[1_1_13rem] flex-col gap-4 border-r border-slate-200 bg-white px-3 py-4 sm:max-w-[13rem]",
            Link { to: Route::Dashboard {}, class: "flex items-center gap-2.5 px-2 text-[15px] font-bold text-slate-900",
                span { class: "inline-flex h-[26px] w-[26px] items-center justify-center rounded-md bg-brand font-mono text-[13px] font-bold text-on-brand", "C" }
                "Capybara"
            }
            NavGroup { label: "Trade",
                Link { to: Route::Trading {}, class: NAV_ITEM, active_class: NAV_ACTIVE, "Trading" }
                Link { to: Route::Scanner {}, class: NAV_ITEM, active_class: NAV_ACTIVE, "Scanner" }
                Link { to: Route::Ideas {}, class: NAV_ITEM, active_class: NAV_ACTIVE, "Ideas" }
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

/// Equity and today's change, account-wide, on every protected screen.
///
/// `GET /account/equity` lives on core-api's submit router, which is mounted
/// only when the order path is armed: a disarmed host answers 404, and that
/// renders as "unavailable", never as $0.00.
#[component]
fn AccountBar() -> Element {
    let tick = crate::components::ui::use_tick(ACCOUNT_REFRESH_MS);
    let equity = use_resource(move || async move {
        let _ = tick();
        crate::api::account_equity().await
    });
    let figures = match equity() {
        Some(Ok(v)) => match (parse_money(&v.equity), parse_money(&v.last_equity)) {
            (Some(eq), Some(last)) => Some((eq, change_against(eq, last))),
            _ => None,
        },
        _ => None,
    };
    let state = match (&figures, equity()) {
        (Some(_), _) => "ready",
        (None, None) => "loading",
        _ => "unavailable",
    };
    rsx! {
        div {
            role: "region",
            "aria-label": "Account, account-wide",
            class: "flex flex-wrap items-baseline gap-x-7 gap-y-1 border-b border-slate-200 bg-slate-50 px-6 py-2.5 text-[13px] text-slate-600",
            span { class: MICRO_LABEL, "Account · account-wide" }
            if let Some((eq, change)) = figures {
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
            } else if state == "loading" {
                span { class: "text-slate-500", "Loading account…" }
            } else {
                span { class: chip_class(Tone::Warn), "Account unavailable" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
