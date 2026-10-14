//! The Net worth screen (DECISIONS 18): bank, investment and loan balances
//! from Plaid, read-only.
//!
//! Nothing here moves money or touches the trading account. Connecting a
//! bank runs Plaid Link in the browser; the public token it returns goes to
//! core-api (human sessions only), which hands it to bank-sync. The
//! brokerage figures elsewhere in the app are the paper account and are
//! deliberately not added in here.
//!
//! As on the other screens, "loading", "could not load" and "nothing
//! linked yet" are different states and must not look alike.
use dioxus::prelude::*;
use serde::Deserialize;

use crate::api::{
    self, BankAccountView, BankActionOutcome, BankHistory, BankItemView, BankSummary,
};

/// Display order and labels for asset classes (liabilities last).
pub const CLASSES: &[(&str, &str)] = &[
    ("cash", "Cash"),
    ("investments", "Investments"),
    ("retirement", "Retirement"),
    ("crypto", "Crypto"),
    ("other", "Other"),
    ("credit", "Credit cards"),
    ("loans", "Loans"),
];

pub fn class_label(class: &str) -> &str {
    CLASSES
        .iter()
        .find(|(k, _)| *k == class)
        .map(|(_, v)| *v)
        .unwrap_or("Other")
}

/// What an item's stored error means for the operator, in words.
pub fn item_problem(code: Option<&str>) -> Option<&'static str> {
    match code? {
        "ITEM_LOGIN_REQUIRED" | "PENDING_EXPIRATION" | "PENDING_DISCONNECT" => {
            Some("Needs you to sign in again: disconnect it and connect it again.")
        }
        "TOKEN_UNREADABLE" => {
            Some("Its stored credential can no longer be read: disconnect it and connect it again.")
        }
        "INSTITUTION_DOWN" | "INSTITUTION_NOT_RESPONDING" | "INSTITUTION_NOT_AVAILABLE" => Some(
            "The bank is not responding right now. Balances shown are from the last good sync.",
        ),
        "RATE_LIMIT_EXCEEDED" => {
            Some("Plaid asked us to slow down. The next scheduled sync will retry.")
        }
        _ => Some("The last sync failed. Balances shown are from the last good sync."),
    }
}

/// "$1,234.56" from a decimal string, keeping the digits as given (no
/// float). A leading minus becomes "−$".
pub fn money(s: &str) -> String {
    let (neg, digits) = match s.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, s),
    };
    let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    let frac = match frac.len() {
        0 => "00".to_string(),
        1 => format!("{frac}0"),
        _ => frac.to_string(),
    };
    format!("{}${grouped}.{frac}", if neg { "−" } else { "" })
}

/// Polyline points for the history chart, scaled into `w`×`h`. Parsing to
/// f64 happens here and only here: it decides where a pixel goes, never a
/// number anyone reads.
pub fn chart_points(values: &[&str], w: f64, h: f64) -> String {
    let ys: Vec<f64> = values
        .iter()
        .filter_map(|v| v.parse::<f64>().ok())
        .collect();
    if ys.len() < 2 {
        return String::new();
    }
    let (lo, hi) = ys
        .iter()
        .fold((f64::MAX, f64::MIN), |(a, b), y| (a.min(*y), b.max(*y)));
    let span = if hi > lo { hi - lo } else { 1.0 };
    let step = w / (ys.len() - 1) as f64;
    ys.iter()
        .enumerate()
        .map(|(i, y)| format!("{:.1},{:.1}", i as f64 * step, h - (y - lo) / span * h))
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Deserialize)]
#[cfg_attr(not(feature = "web"), allow(dead_code))]
struct LinkResult {
    kind: String,
    #[serde(default)]
    public_token: Option<String>,
    #[serde(default)]
    institution_id: Option<String>,
    #[serde(default)]
    institution_name: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Loads Plaid Link from Plaid's CDN, opens it with the link token sent
/// from Rust, and sends back exactly one result.
#[cfg_attr(not(feature = "web"), allow(dead_code))]
const PLAID_LINK_JS: &str = r#"
const token = await dioxus.recv();
function load() {
  return new Promise((resolve, reject) => {
    if (window.Plaid) return resolve();
    const s = document.createElement('script');
    s.src = 'https://cdn.plaid.com/link/v2/stable/link-initialize.js';
    s.onload = () => resolve();
    s.onerror = () => reject(new Error('Plaid Link could not be loaded'));
    document.head.appendChild(s);
  });
}
try {
  await load();
  const handler = window.Plaid.create({
    token,
    onSuccess: (public_token, metadata) => {
      const inst = (metadata && metadata.institution) || {};
      dioxus.send({ kind: 'success', public_token,
        institution_id: inst.institution_id || null, institution_name: inst.name || null });
      handler.destroy();
    },
    onExit: (err) => {
      dioxus.send({ kind: 'exit',
        message: err ? (err.display_message || err.error_message || err.error_code || null) : null });
      handler.destroy();
    },
  });
  handler.open();
} catch (e) {
  dioxus.send({ kind: 'exit', message: String((e && e.message) || e) });
}
"#;

fn outcome_message(o: BankActionOutcome) -> Result<String, String> {
    match o {
        BankActionOutcome::Ok { body } => Ok(body),
        BankActionOutcome::Refused { message, .. } => Err(message),
        BankActionOutcome::Unreachable => Err(
            "Could not reach the server. The request may have arrived; refresh before retrying."
                .into(),
        ),
    }
}

#[component]
pub fn NetWorth() -> Element {
    // `use_resource`, never `use_server_future` (see `crate::auth::RequireAuth`).
    let mut summary = use_resource(move || async move { api::bank_summary().await });
    let mut history = use_resource(move || async move { api::bank_history(365).await });
    let mut notice = use_signal(|| Option::<(bool, String)>::None);
    let mut busy = use_signal(|| false);
    let csrf = crate::csrf::use_csrf_state();
    let token = csrf.token().map(str::to_string);
    let ready = !busy() && !csrf.is_pending();

    let connect = {
        let token = token.clone();
        move |_| {
            if busy() {
                return;
            }
            busy.set(true);
            notice.set(None);
            let token = token.clone();
            spawn(async move {
                let result = connect_bank(token).await;
                match result {
                    Ok(Some(msg)) => notice.set(Some((true, msg))),
                    Ok(None) => {}
                    Err(msg) => notice.set(Some((false, msg))),
                }
                summary.restart();
                history.restart();
                busy.set(false);
            });
        }
    };
    let sync_now = {
        let token = token.clone();
        move |_| {
            if busy() {
                return;
            }
            busy.set(true);
            notice.set(None);
            let token = token.clone();
            spawn(async move {
                match api::bank_sync_now(token)
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(outcome_message)
                {
                    Ok(_) => notice.set(Some((true, "Synced.".into()))),
                    Err(m) => notice.set(Some((false, m))),
                }
                summary.restart();
                history.restart();
                busy.set(false);
            });
        }
    };

    rsx! {
        div { class: "min-w-0",
            div { class: "mx-auto max-w-6xl p-6",
                div { class: "mb-4 flex flex-wrap items-end justify-between gap-3",
                    div {
                        h1 { class: "mb-1 text-2xl font-bold tracking-tight text-slate-900", "Net worth" }
                        p { class: "text-sm text-slate-500",
                            "Bank, investment and loan balances from Plaid. Read-only: nothing here moves money. The trading account is not included."
                        }
                    }
                    div { class: "flex gap-2",
                        button {
                            r#type: "button",
                            disabled: !ready,
                            class: "inline-flex min-h-9 items-center rounded-lg bg-brand px-3 text-sm font-semibold text-on-brand hover:opacity-90 disabled:opacity-50",
                            onclick: connect,
                            "Connect a bank"
                        }
                        button {
                            r#type: "button",
                            disabled: !ready,
                            class: "rounded border border-slate-300 bg-white px-3 py-1.5 text-sm text-slate-700 disabled:opacity-50",
                            onclick: sync_now,
                            "Sync now"
                        }
                    }
                }
                if let Some((ok, msg)) = notice() {
                    div { class: if ok { "mb-4 rounded-md bg-emerald-50 p-3 text-sm text-emerald-800" } else { "mb-4 rounded-md bg-red-50 p-3 text-sm text-red-700" },
                        "{msg}"
                    }
                }
                match summary() {
                    None => rsx! { div { class: "text-sm text-slate-500", "Loading balances…" } },
                    Some(Err(_)) => rsx! {
                        div { class: "rounded-md bg-red-50 p-4 text-sm text-red-700",
                            "Could not load balances. Banking may not be set up on this deployment, or bank-sync is down. This is an error, not an empty list."
                        }
                    },
                    Some(Ok(s)) if s.items.is_empty() => rsx! {
                        div { class: "rounded-xl border border-slate-200 bg-white p-6 text-sm text-slate-600",
                            "No banks connected yet. Use Connect a bank to link one through Plaid."
                        }
                    },
                    Some(Ok(s)) => rsx! {
                        Totals { summary: s.clone() }
                        History { history: history() }
                        Banks { items: s.items.clone(), token: token.clone(), on_change: move |m: (bool, String)| { notice.set(Some(m)); summary.restart(); history.restart(); } }
                        Accounts { accounts: s.accounts.clone(), items: s.items.clone() }
                    },
                }
            }
        }
    }
}

/// Run the whole connect flow. `Ok(Some)` is a message to show, `Ok(None)`
/// means the operator closed Link without linking.
#[cfg_attr(not(feature = "web"), allow(unused_variables))]
async fn connect_bank(token: Option<String>) -> Result<Option<String>, String> {
    let link_token = api::bank_link_token(token.clone())
        .await
        .map_err(|e| e.to_string())
        .and_then(outcome_message)?;
    let link_token = serde_json::from_str::<serde_json::Value>(&link_token)
        .ok()
        .and_then(|v| {
            v.get("link_token")
                .and_then(|t| t.as_str())
                .map(str::to_string)
        })
        .ok_or_else(|| "The server did not return a Link token.".to_string())?;

    #[cfg(feature = "web")]
    {
        let mut eval = document::eval(PLAID_LINK_JS);
        eval.send(link_token)
            .map_err(|_| "Could not start Plaid Link.".to_string())?;
        let r: LinkResult = eval
            .recv()
            .await
            .map_err(|_| "Plaid Link closed unexpectedly.".to_string())?;
        if r.kind != "success" {
            return match r.message {
                Some(m) => Err(format!("Plaid Link: {m}")),
                None => Ok(None),
            };
        }
        let public = r.public_token.ok_or("Plaid Link returned no token.")?;
        let name = r.institution_name.clone();
        api::bank_link(public, r.institution_id, r.institution_name, token)
            .await
            .map_err(|e| e.to_string())
            .and_then(outcome_message)?;
        Ok(Some(format!(
            "Connected {}.",
            name.unwrap_or_else(|| "the bank".into())
        )))
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = link_token;
        Err("Plaid Link runs in the browser only.".into())
    }
}

#[component]
fn Totals(summary: BankSummary) -> Element {
    let t = &summary.totals;
    let excluded: u32 = t.excluded.values().sum();
    rsx! {
        div { class: "mb-4 grid grid-cols-1 gap-3 sm:grid-cols-3",
            div { class: "rounded-xl border border-slate-200 bg-white p-4",
                div { class: "text-xs text-slate-500", "Net worth" }
                div { class: "font-mono text-2xl font-semibold text-slate-900", "{money(&t.net_worth)}" }
            }
            div { class: "rounded-xl border border-slate-200 bg-white p-4",
                div { class: "text-xs text-slate-500", "Assets" }
                div { class: "font-mono text-xl text-slate-800", "{money(&t.assets)}" }
            }
            div { class: "rounded-xl border border-slate-200 bg-white p-4",
                div { class: "text-xs text-slate-500", "Owed" }
                div { class: "font-mono text-xl text-slate-800", "{money(&t.liabilities)}" }
            }
        }
        div { class: "mb-4 flex flex-wrap gap-2 text-xs",
            for (class , label) in CLASSES.iter().copied() {
                if let Some(v) = t.by_class.get(class) {
                    span { key: "{class}", class: "rounded bg-white px-2 py-1 text-slate-600 shadow-sm",
                        "{label} "
                        span { class: "font-mono text-slate-800", "{money(v)}" }
                    }
                }
            }
        }
        if excluded > 0 {
            p { class: "mb-4 text-xs text-amber-700",
                "{excluded} account(s) are listed below but not counted: no balance reported, or not in US dollars."
            }
        }
    }
}

#[component]
fn History(history: Option<Result<BankHistory, ServerFnError>>) -> Element {
    match history {
        Some(Ok(h)) if h.snapshots.len() >= 2 => {
            let values: Vec<&str> = h.snapshots.iter().map(|s| s.net_worth.as_str()).collect();
            let points = chart_points(&values, 600.0, 80.0);
            let first = h
                .snapshots
                .first()
                .map(|s| s.day.clone())
                .unwrap_or_default();
            let last = h
                .snapshots
                .last()
                .map(|s| s.day.clone())
                .unwrap_or_default();
            rsx! {
                div { class: "mb-4 rounded-xl border border-slate-200 bg-white p-4",
                    div { class: "mb-2 text-xs text-slate-500", "Net worth, {first} to {last}" }
                    svg { view_box: "0 0 600 80", class: "h-20 w-full text-brand", preserve_aspect_ratio: "none",
                        role: "img",
                        "aria-label": "Net worth history, one point per day",
                        polyline { points: "{points}", fill: "none", stroke: "currentColor", stroke_width: "2", vector_effect: "non-scaling-stroke" }
                    }
                }
            }
        }
        Some(Ok(_)) => rsx! {
            p { class: "mb-4 text-xs text-slate-500", "History builds up one point per day from the first sync." }
        },
        Some(Err(_)) => {
            rsx! { p { class: "mb-4 text-xs text-red-600", "History is unavailable." } }
        }
        None => rsx! {},
    }
}

#[component]
fn Banks(
    items: Vec<BankItemView>,
    token: Option<String>,
    on_change: EventHandler<(bool, String)>,
) -> Element {
    let mut confirming = use_signal(|| Option::<String>::None);
    let mut busy = use_signal(|| false);
    rsx! {
        div { class: "mb-4 rounded-xl border border-slate-200 bg-white",
            div { class: "border-b border-slate-100 px-4 py-2 text-sm font-medium text-slate-700", "Connected banks" }
            for item in items {
                {
                    let id = item.item_id.clone();
                    let name = item.institution_name.clone().unwrap_or_else(|| "Unnamed bank".into());
                    let problem = item_problem(item.last_error_code.as_deref());
                    let synced = item.last_synced_at.clone().map(|t| t.chars().take(16).collect::<String>().replace('T', " ")).unwrap_or_else(|| "never".into());
                    let is_confirming = confirming().as_deref() == Some(id.as_str());
                    let token = token.clone();
                    rsx! {
                        div { key: "{id}", class: "flex flex-wrap items-center justify-between gap-2 border-b border-slate-50 px-4 py-2 text-sm",
                            div {
                                div { class: "text-slate-800", "{name}" }
                                div { class: "text-xs text-slate-500", "Last synced {synced} UTC" }
                                if let Some(p) = problem {
                                    div { class: "text-xs text-amber-700", "{p}" }
                                }
                            }
                            if is_confirming {
                                span { class: "flex items-center gap-2 text-xs",
                                    "Disconnect {name}? Its accounts disappear from this screen."
                                    button {
                                        r#type: "button",
                                        disabled: busy(),
                                        class: "rounded bg-red-600 px-2 py-1 text-white disabled:opacity-50",
                                        onclick: {
                                            let id = id.clone();
                                            let name = name.clone();
                                            move |_| {
                                                busy.set(true);
                                                let id = id.clone();
                                                let name = name.clone();
                                                let token = token.clone();
                                                spawn(async move {
                                                    let r = api::bank_remove(id, token).await.map_err(|e| e.to_string()).and_then(outcome_message);
                                                    confirming.set(None);
                                                    busy.set(false);
                                                    on_change.call(match r {
                                                        Ok(_) => (true, format!("Disconnected {name}.")),
                                                        Err(m) => (false, m),
                                                    });
                                                });
                                            }
                                        },
                                        "Disconnect"
                                    }
                                    button { r#type: "button", class: "text-slate-500", onclick: move |_| confirming.set(None), "Cancel" }
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    class: "text-xs text-slate-500 hover:text-red-700",
                                    onclick: move |_| confirming.set(Some(id.clone())),
                                    "Disconnect"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn Accounts(accounts: Vec<BankAccountView>, items: Vec<BankItemView>) -> Element {
    let bank_of = |item_id: &str| {
        items
            .iter()
            .find(|i| i.item_id == item_id)
            .and_then(|i| i.institution_name.clone())
            .unwrap_or_default()
    };
    rsx! {
        div { class: "rounded-xl border border-slate-200 bg-white",
            table { class: "w-full text-sm",
                thead {
                    tr { class: "border-b border-slate-100 text-left text-xs text-slate-500",
                        th { class: "px-4 py-2", "Account" }
                        th { class: "px-4 py-2", "Bank" }
                        th { class: "px-4 py-2", "Class" }
                        th { class: "px-4 py-2 text-right", "Balance" }
                        th { class: "px-4 py-2 text-right", "Available / limit" }
                    }
                }
                tbody {
                    for (class , label) in CLASSES.iter().copied() {
                        for a in accounts.iter().filter(|a| a.asset_class == class) {
                            tr { key: "{a.account_id}", class: "border-b border-slate-50",
                                td { class: "px-4 py-2 text-slate-800",
                                    "{a.name}"
                                    if let Some(m) = &a.mask { span { class: "ml-1 text-xs text-slate-400", "••{m}" } }
                                }
                                td { class: "px-4 py-2 text-slate-600", "{bank_of(&a.item_id)}" }
                                td { class: "px-4 py-2 text-slate-600", "{label}" }
                                td { class: "px-4 py-2 text-right font-mono",
                                    match (&a.current, a.currency.as_deref()) {
                                        (Some(c), Some("USD")) => rsx! { "{money(c)}" },
                                        (Some(c), Some(cur)) => rsx! { "{c} {cur}" },
                                        (Some(c), None) => rsx! { "{c}" },
                                        (None, _) => rsx! { span { class: "text-slate-400", "not reported" } },
                                    }
                                }
                                td { class: "px-4 py-2 text-right font-mono text-slate-500",
                                    match (&a.available, &a.credit_limit) {
                                        (_, Some(l)) => rsx! { "limit {money(l)}" },
                                        (Some(v), None) => rsx! { "{money(v)}" },
                                        (None, None) => rsx! { "" },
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
    use super::*;

    #[test]
    fn money_groups_digits_and_keeps_them_exact() {
        assert_eq!(money("1234567.891"), "$1,234,567.891");
        assert_eq!(money("0.1"), "$0.10");
        assert_eq!(money("1000"), "$1,000.00");
        assert_eq!(money("-410.50"), "−$410.50");
        assert_eq!(money("999"), "$999.00");
    }

    #[test]
    fn problems_are_explained_and_healthy_items_have_none() {
        assert_eq!(item_problem(None), None);
        assert!(item_problem(Some("ITEM_LOGIN_REQUIRED"))
            .unwrap()
            .contains("sign in again"));
        assert!(item_problem(Some("SOMETHING_NEW")).is_some());
    }

    #[test]
    fn chart_needs_two_points_and_stays_in_bounds() {
        assert_eq!(chart_points(&["1"], 100.0, 10.0), "");
        assert_eq!(
            chart_points(&["0", "10"], 100.0, 10.0),
            "0.0,10.0 100.0,0.0"
        );
        assert_eq!(
            chart_points(&["5", "5"], 100.0, 10.0),
            "0.0,10.0 100.0,10.0"
        );
    }

    #[test]
    fn every_class_has_a_label() {
        assert_eq!(class_label("retirement"), "Retirement");
        assert_eq!(class_label("whatever"), "Other");
    }
}
