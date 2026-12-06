//! Messages. HTML parse mode, every dynamic string escaped (MarkdownV2
//! escaping is a known trouble spot in teloxide). Every figure is the decimal
//! string core-api sent: nothing here parses money to a float or rounds it.
//! No core-api error text is ever rendered, only fixed codes.

use serde_json::Value;

use crate::alerts::state::{Effect, Entry};

/// Telegram's limit on a message's text.
pub const MAX_TEXT: usize = 4096;

pub fn esc(s: &str) -> String {
    teloxide::utils::html::escape(s)
}

fn v(x: &Value) -> String {
    match x {
        Value::String(s) => esc(s),
        Value::Null => "—".into(),
        other => esc(&other.to_string()),
    }
}

pub fn mode_tag(mode: Option<&str>) -> &'static str {
    crate::alerts::mode_tag(mode)
}

/// Cut to Telegram's limit on a LINE boundary, marking the cut: every
/// element the renderers open is closed within its line, so a cut between
/// lines never splits a tag or an entity (a split one is a 400 from
/// Telegram, and the operator gets nothing).
pub fn cap(text: String) -> String {
    if text.chars().count() <= MAX_TEXT {
        return text;
    }
    let room: String = text.chars().take(MAX_TEXT - 2).collect();
    // A line break in the second half of the room is the cut; a text with no
    // usable break (one long line) is cut on a character as before.
    let mut out = match room.rfind('\n').filter(|c| *c >= room.len() / 2) {
        Some(c) => {
            let mut o = room[..c].to_string();
            o.push('\n');
            o
        }
        None => room,
    };
    out.push('…');
    out
}

/// At most this many rows in a list reply; the rest is a count. A row is
/// about 70 characters, so forty stay well inside Telegram's 4096.
const MAX_ROWS: usize = 40;

fn more(t: &mut String, total: usize) {
    if total > MAX_ROWS {
        t.push_str(&format!(
            "… and {} more; see the blotter.\n",
            total - MAX_ROWS
        ));
    }
}

fn hms(ns: i64) -> String {
    let secs = ns.div_euclid(1_000_000_000);
    let (h, m) = ((secs / 3600) % 24, (secs / 60) % 60);
    format!("{h:02}:{m:02} UTC")
}

fn duration(from_ns: i64, to_ns: i64) -> String {
    let secs = ((to_ns - from_ns) / 1_000_000_000).max(0);
    if secs < 90 {
        format!("{secs} s")
    } else if secs < 5400 {
        format!("{} min", secs / 60)
    } else {
        format!("{} h {:02} min", secs / 3600, (secs / 60) % 60)
    }
}

/// One alert effect as a message.
/// One index-watch event (DECISIONS 44), sent once. The headline and the
/// detail are untrusted vendor text and the watch's own words: escaped like
/// everything else, and a link only when it is http(s).
pub fn watch_event(e: &Value, mode: Option<&str>) -> String {
    let tag = mode_tag(mode);
    let sev = match e["severity"].as_str() {
        Some("page") => "PAGE",
        Some("warn") => "WARN",
        _ => "INFO",
    };
    let title = e["title"].as_str().unwrap_or("INDEX WATCH EVENT");
    let detail = e["detail"].as_str().unwrap_or("");
    let mut t = format!("<b>{sev}  {}</b>  {tag}\n{}", esc(title), esc(detail));
    if let Some(url) = e["url"]
        .as_str()
        .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
    {
        t.push_str(&format!("\n<a href=\"{}\">source</a>", esc(url)));
    }
    if let Some(at) = e["observed_at_ns"].as_i64() {
        t.push_str(&format!("\nAt {}", hms(at)));
    }
    t.push_str(&format!(
        "  <code>watch:{}</code>",
        e["id"].as_i64().unwrap_or(0)
    ));
    cap(t)
}

/// A desk recommendation (DECISIONS 45, W7): the action, its source and
/// horizon, why, and what would make it wrong. Never a price, never an
/// order; labelled unvalidated until its source passes the pre-registered
/// test.
pub fn watch_recommendation(r: &Value, mode: Option<&str>) -> String {
    let tag = mode_tag(mode);
    let action = match r["action"].as_str().unwrap_or("") {
        "consider_entry" => "CONSIDER ENTRY (long only)",
        "wait" => "WAIT",
        "no_new_entries" => "NO NEW ENTRIES",
        "stay_flat" => "STAY FLAT",
        _ => "RECOMMENDATION",
    };
    let source = match r["source"].as_str().unwrap_or("") {
        "sweep" => "LLM sweep",
        "rules" => "rules",
        other => other,
    };
    let horizon = r["horizon"].as_str().unwrap_or("?");
    let mut t = format!(
        "<b>{action}</b>  {tag}\nUNVALIDATED · {} · {}\n{}",
        esc(source),
        esc(horizon),
        esc(r["why"].as_str().unwrap_or(""))
    );
    let wrong: Vec<&str> = r["invalidation"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).take(3).collect())
        .unwrap_or_default();
    if !wrong.is_empty() {
        t.push_str(&format!("\nWrong if: {}", esc(&wrong.join("; "))));
    }
    if let Some(at) = r["issued_at_ns"].as_i64() {
        t.push_str(&format!("\nAt {}", hms(at)));
    }
    t.push_str(&format!(
        "  <code>rec:{}</code>\nA recommendation, not an order.",
        r["id"].as_i64().unwrap_or(0)
    ));
    cap(t)
}

/// A frontier model's take on a page (W3), after the page itself.
pub fn watch_review(r: &Value, mode: Option<&str>) -> String {
    let tag = mode_tag(mode);
    let o = &r["output"];
    let wave: Vec<&str> = r["wave_symbols"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let more = if wave.len() > 1 {
        format!(
            " (one take on {} pages: {})",
            wave.len(),
            esc(&wave.join(", "))
        )
    } else {
        String::new()
    };
    let mut t = format!(
        "<b>TAKE</b>  {tag}\nOn: {}{more}\n{}",
        esc(r["event_title"].as_str().unwrap_or("")),
        esc(o["take"].as_str().unwrap_or(""))
    );
    let list = |k: &str| -> Vec<String> {
        o[k].as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .take(3)
                    .map(esc)
                    .collect()
            })
            .unwrap_or_default()
    };
    let (yes, no) = (list("confirms"), list("undoes"));
    if !yes.is_empty() {
        t.push_str(&format!("\nWould confirm: {}", yes.join("; ")));
    }
    if !no.is_empty() {
        t.push_str(&format!("\nWould undo: {}", no.join("; ")));
    }
    t.push_str(&format!(
        "\n<code>review:{}</code> {}\nA model's read, not a recommendation.",
        r["id"].as_i64().unwrap_or(0),
        esc(r["model"].as_str().unwrap_or(""))
    ));
    cap(t)
}

pub fn alert(entry: &Entry, fx: &Effect, mode: Option<&str>, now_ns: i64) -> String {
    let tag = mode_tag(mode);
    let sev = entry.severity.label();
    let title = esc(&entry.title);
    let text = match fx {
        Effect::Fire { since_ns, detail } => format!(
            "<b>{sev}  {title}</b>  {tag}\n{}\nSince {}  <code>{}</code>",
            esc(detail),
            hms(*since_ns),
            esc(&entry.key)
        ),
        Effect::Remind { since_ns, detail } => format!(
            "<b>{sev}  STILL {title}</b>  {tag}\n{}\nFor {}  <code>{}</code>",
            esc(detail),
            duration(*since_ns, now_ns),
            esc(&entry.key)
        ),
        Effect::Resolve { since_ns } => format!(
            "<b>RESOLVED  {title}</b>  {tag}\nAfter {}  <code>{}</code>",
            duration(*since_ns, now_ns),
            esc(&entry.key)
        ),
        Effect::CouldNotCheck { reason, firing } => {
            let source = entry.key.strip_prefix("check:").unwrap_or(&entry.key);
            let standing = if *firing {
                "Its firing alert stands; it is not resolved."
            } else {
                "This is unknown, not all clear."
            };
            format!(
                "<b>UNKNOWN  could not check {}</b>  {tag}\n{} for {} reads in a row. {standing}",
                esc(source),
                esc(reason),
                entry.unknown_streak
            )
        }
        Effect::CheckRecovered { firing } => {
            let source = entry.key.strip_prefix("check:").unwrap_or(&entry.key);
            format!(
                "<b>OK  {} can be checked again</b>  {tag}\n{}",
                esc(source),
                // A key already firing and inside its reminder interval
                // sends nothing on recovery, so this line promises no
                // message; a new fire or a resolve follows on its own.
                if *firing {
                    "A condition from it is firing; its alert stands, not resolved."
                } else {
                    "Nothing is firing from it."
                }
            )
        }
    };
    cap(text)
}

/// "Nothing is firing" is only true when nothing is unknown either.
fn unchecked_line(text: &mut String, unchecked: &[&Entry]) {
    if !unchecked.is_empty() {
        let names: Vec<&str> = unchecked
            .iter()
            .map(|e| e.key.strip_prefix("check:").unwrap_or(&e.key))
            .collect();
        text.push_str(&format!(
            "\nCould not check {}: {}. This is unknown, not all clear.",
            unchecked.len(),
            esc(&names.join(", "))
        ));
    }
}

pub fn startup(build: &str, mode: Option<&str>, firing: &[&Entry], unchecked: &[&Entry]) -> String {
    let mut text = format!(
        "<b>telegram-bot up</b>  {}\nbuild <code>{}</code>, long polling, alerts on.\n",
        mode_tag(mode),
        esc(build)
    );
    if firing.is_empty() && unchecked.is_empty() {
        text.push_str("Nothing is firing.");
    } else if !firing.is_empty() {
        text.push_str(&format!("Firing now ({}):\n", firing.len()));
        for e in firing {
            text.push_str(&format!(
                "• {} <code>{}</code>: {}\n",
                e.severity.label(),
                esc(&e.key),
                esc(e.detail().unwrap_or(""))
            ));
        }
    }
    unchecked_line(&mut text, unchecked);
    cap(text)
}

/// The daily line that proves the bot is alive. Silent (INFO).
pub fn digest(
    mode: Option<&str>,
    build: &str,
    up_secs: i64,
    last_cycle_age_secs: i64,
    sends_failed: u64,
    firing: &[&Entry],
    unchecked: &[&Entry],
) -> String {
    let mut t = format!(
        "<b>daily</b>  {}\nup {}, build <code>{}</code>; last complete check {} s ago; sends failed since the last digest: {}.\n",
        mode_tag(mode),
        duration(0, up_secs * 1_000_000_000),
        esc(build),
        last_cycle_age_secs,
        sends_failed
    );
    if firing.is_empty() && unchecked.is_empty() {
        t.push_str("Nothing is firing.");
    } else if !firing.is_empty() {
        t.push_str(&format!("Firing ({}):\n", firing.len()));
        for e in firing {
            t.push_str(&format!(
                "• {} <code>{}</code>\n",
                e.severity.label(),
                esc(&e.key)
            ));
        }
    }
    unchecked_line(&mut t, unchecked);
    cap(t)
}

/// Telegram answered getUpdates with 409: another consumer holds this token.
pub fn conflict(mode: Option<&str>) -> String {
    format!(
        "<b>PAGE</b> {} another consumer is polling this bot token (Telegram 409). \
         Either two pods are running, or the token has leaked and someone else is reading your commands: \
         check <code>kubectl -n trading get pods -l app=telegram-bot</code>, then revoke the token with BotFather if it is not a second pod.",
        mode_tag(mode)
    )
}

pub fn help(actions_enabled: bool) -> String {
    let mut t = String::from(
        "<b>Commands</b>\n\
         /status — mode, arming, risk checks, order path, what is firing\n\
         /positions — broker positions, ledger and stop coverage (account-wide)\n\
         /orders [n] — the newest n orders (default 10)\n\
         /account — equity, cash, buying power\n\
         /ideas — ideas ready to act on\n\
         /budget — today's LLM spend against the caps\n\
         /help — this list\n\n",
    );
    if actions_enabled {
        t.push_str("Actions are armed on this host; their commands arrive in the next slice.\n");
    } else {
        t.push_str("This slice places no orders. Actions, if they come, are a later slice behind TELEGRAM_ACTIONS_ENABLED and the operator's own token; strategy activation stays on the admin screens.\n");
    }
    cap(t)
}

/// `/status`: capabilities, order path, feeds, and the firing keys.
pub fn status(
    caps: Option<&Value>,
    order_path: Option<&Value>,
    feeds: Option<&Value>,
    firing: &[&Entry],
    unchecked: &[&Entry],
) -> String {
    let mut t = String::new();
    match caps {
        Some(c) => {
            let mode = c["mode"].as_str();
            t.push_str(&format!(
                "<b>Status</b>  {}\nsubmit {}, reconcile {}\n",
                mode_tag(mode),
                on_off(c["submit_enabled"].as_bool()),
                on_off(c["reconcile_enabled"].as_bool())
            ));
            let degraded: Vec<String> = c["risk_degraded"]
                .as_array()
                .map(|a| a.iter().map(v).collect())
                .unwrap_or_default();
            t.push_str(&if degraded.is_empty() {
                "risk checks: healthy\n".to_string()
            } else {
                format!("risk checks DEGRADED: {}\n", degraded.join(", "))
            });
        }
        None => t.push_str("<b>Status</b>  [mode unknown]\ncapabilities: could not read\n"),
    }
    match order_path {
        Some(o) => t.push_str(&format!(
            "reconcile: {} (last pass {} s ago); broker updates: {}\n",
            v(&o["reconcile"]["kind"]),
            v(&o["reconcile"]["last_pass_age_secs"]),
            v(&o["broker_updates"]["kind"])
        )),
        None => t.push_str("order path: could not read\n"),
    }
    match feeds.and_then(|f| f["feeds"].as_array()) {
        Some(rows) => {
            let armed: Vec<String> = rows
                .iter()
                .filter(|f| f["armed"].as_bool() == Some(true))
                .map(|f| {
                    format!(
                        "{}{}",
                        v(&f["name"]),
                        if f["running"].as_bool() == Some(true) {
                            ""
                        } else {
                            " (DOWN)"
                        }
                    )
                })
                .collect();
            t.push_str(&format!(
                "feeds armed: {}\n",
                if armed.is_empty() {
                    "none".into()
                } else {
                    armed.join(", ")
                }
            ));
        }
        None => t.push_str("feeds: could not read\n"),
    }
    if firing.is_empty() && unchecked.is_empty() {
        t.push_str("\nNothing is firing.");
    } else if !firing.is_empty() {
        t.push_str(&format!("\n<b>Firing ({})</b>\n", firing.len()));
        for e in firing {
            t.push_str(&format!(
                "• {} <code>{}</code>\n",
                e.severity.label(),
                esc(&e.key)
            ));
        }
    }
    unchecked_line(&mut t, unchecked);
    cap(t)
}

fn on_off(b: Option<bool>) -> &'static str {
    match b {
        Some(true) => "on",
        Some(false) => "off",
        None => "unknown",
    }
}

/// `/positions`: broker truth, with the ledger net and stop coverage beside
/// it. Account-wide, and says so (principle 9).
pub fn positions(
    positions: &Value,
    ledger: Option<&Value>,
    protection: Option<&Value>,
    mode: Option<&str>,
) -> String {
    let rows = positions.as_array().cloned().unwrap_or_default();
    let mut t = format!("<b>Positions</b>  {}  account-wide\n", mode_tag(mode));
    if rows.is_empty() {
        t.push_str("Flat: no positions at the broker.\n");
    }
    for p in rows.iter().take(MAX_ROWS) {
        let id = p["instrument_id"].as_str().unwrap_or("?");
        let net = ledger
            .and_then(|l| l.as_array())
            .and_then(|a| a.iter().find(|r| r["instrument_id"] == id))
            .map(|r| v(&r["net_qty"]))
            .unwrap_or_else(|| "—".into());
        let cover = protection
            .and_then(|pr| pr["positions"].as_array())
            .and_then(|a| a.iter().find(|r| r["instrument_id"] == id))
            .map(|r| {
                let st = v(&r["status"]);
                if r["alarm"].as_bool() == Some(true) {
                    format!("{st} ⚠")
                } else {
                    st
                }
            })
            .unwrap_or_else(|| "—".into());
        t.push_str(&format!(
            "• <code>{}</code> {} {} @ {}  mv {}  upl {}\n  ledger {}, stops: {}\n",
            esc(id),
            v(&p["side"]),
            v(&p["qty"]),
            v(&p["avg_price"]),
            v(&p["market_value"]),
            v(&p["unrealized_pl"]),
            net,
            cover
        ));
    }
    more(&mut t, rows.len());
    cap(t)
}

pub fn orders(list: &Value, mode: Option<&str>) -> String {
    let rows = list.as_array().cloned().unwrap_or_default();
    let mut t = format!(
        "<b>Orders</b>  {}  account-wide, newest first\n",
        mode_tag(mode)
    );
    if rows.is_empty() {
        t.push_str("None.\n");
    }
    for o in rows.iter().take(MAX_ROWS) {
        t.push_str(&format!(
            "• <code>{}</code> {} {} {}  {}  filled {} @ {}\n",
            v(&o["instrument_id"]),
            v(&o["side"]),
            v(&o["qty"]),
            v(&o["origin"]),
            v(&o["status"]),
            v(&o["filled_qty"]),
            v(&o["avg_fill_px"])
        ));
    }
    more(&mut t, rows.len());
    cap(t)
}

pub fn account(a: &Value, mode: Option<&str>) -> String {
    cap(format!(
        "<b>Account</b>  {}  account-wide\nequity {} (last {})\ncash {}  buying power {}\nstatus {}{}{}",
        mode_tag(mode),
        v(&a["equity"]),
        v(&a["last_equity"]),
        v(&a["cash"]),
        v(&a["buying_power"]),
        v(&a["status"]),
        if a["pattern_day_trader"].as_bool() == Some(true) { ", PDT flagged" } else { "" },
        if a["trading_blocked"].as_bool() == Some(true) { ", TRADING BLOCKED" } else { "" },
    ))
}

/// `GET /ideas` answers `{"ideas": [...]}`, never a bare array.
pub fn ideas(list: &Value, mode: Option<&str>) -> String {
    let rows: Vec<&Value> = list["ideas"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|i| matches!(i["effective_status"].as_str(), Some("analyzed" | "loaded")))
                .collect()
        })
        .unwrap_or_default();
    let mut t = format!("<b>Ideas ready</b>  {}\n", mode_tag(mode));
    if rows.is_empty() {
        t.push_str("None right now.\n");
    }
    for i in rows.iter().take(15) {
        let rr = i["gate"]["recomputed"]["risk_reward"]
            .as_str()
            .unwrap_or("—");
        t.push_str(&format!(
            "• <code>{}</code> {} entry {} stop {} target {}  R:R {}  gate {}\n",
            v(&i["symbol"]),
            v(&i["direction"]),
            v(&i["entry_px"]),
            v(&i["stop_px"]),
            v(&i["target_px"]),
            esc(rr),
            v(&i["gate"]["verdict"])
        ));
    }
    t.push_str("Levels are the committee's proposal; only your own submit sends an order.");
    cap(t)
}

pub fn budget(ideas: Option<&Value>, briefs: Option<&Value>) -> String {
    let line = |name: &str, b: Option<&Value>| match b {
        Some(b) => format!(
            "{name}: ${} of ${} spent, ${} left\n",
            v(&b["spent_usd"]),
            v(&b["cap_usd"]),
            v(&b["remaining_usd"])
        ),
        None => format!("{name}: could not read\n"),
    };
    cap(format!(
        "<b>LLM budget today</b>\n{}{}",
        line("ideas", ideas),
        line("briefs", briefs)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alerts::state::{Phase, Severity};
    use serde_json::json;

    fn entry() -> Entry {
        Entry {
            key: "protection:AAPL.US".into(),
            title: "POSITION UNPROTECTED".into(),
            severity: Severity::Page,
            phase: Phase::Firing {
                since_ns: 0,
                last_notified_ns: 0,
                detail: "<b>x</b> & y".into(),
            },
            unknown_streak: 0,
            unknown_announced: false,
        }
    }

    #[test]
    fn dynamic_text_is_escaped_and_the_mode_is_on_every_alert() {
        let t = alert(
            &entry(),
            &Effect::Fire {
                since_ns: 0,
                detail: "<b>x</b> & y".into(),
            },
            Some("paper"),
            10_000_000_000,
        );
        assert!(t.contains("&lt;b&gt;x&lt;/b&gt; &amp; y"), "{t}");
        assert!(!t.contains("<b>x</b>"));
        assert!(t.contains("[paper]") && t.contains("PAGE") && t.contains("POSITION UNPROTECTED"));
        let r = alert(
            &entry(),
            &Effect::Resolve { since_ns: 0 },
            Some("live"),
            7_200_000_000_000,
        );
        assert!(
            r.contains("RESOLVED") && r.contains("[live]") && r.contains("2 h 00 min"),
            "{r}"
        );
        let u = alert(
            &entry(),
            &Effect::CouldNotCheck {
                reason: "HTTP 503".into(),
                firing: true,
            },
            None,
            0,
        );
        assert!(
            u.contains("[mode unknown]") && u.contains("not resolved"),
            "{u}"
        );
    }

    #[test]
    fn long_text_is_cut_at_the_telegram_limit() {
        let t = cap("x".repeat(5000));
        assert_eq!(t.chars().count(), MAX_TEXT - 1);
        assert!(t.ends_with('…'));
    }

    #[test]
    fn positions_are_labelled_account_wide_and_carry_the_ledger_and_cover() {
        let p = json!([{"instrument_id": "AAPL.US", "qty": "10", "side": "long", "avg_price": "180.10", "market_value": "1810", "unrealized_pl": "9"}]);
        let l = json!([{"instrument_id": "AAPL.US", "net_qty": "10"}]);
        let pr = json!({"positions": [{"instrument_id": "AAPL.US", "status": "unprotected", "alarm": true}]});
        let t = positions(&p, Some(&l), Some(&pr), Some("paper"));
        assert!(
            t.contains("account-wide") && t.contains("ledger 10") && t.contains("unprotected ⚠"),
            "{t}"
        );
        assert!(positions(&json!([]), None, None, None).contains("Flat"));
    }

    #[test]
    fn ideas_say_who_submits() {
        // core-api's wire shape: an envelope, not a bare array.
        let i = json!({"ideas": [{"symbol": "NVDA", "effective_status": "analyzed", "direction": "short", "entry_px": "213", "stop_px": "216.5", "target_px": "205", "gate": {"verdict": "Pass", "recomputed": {"risk_reward": "2.28"}}},
                       {"symbol": "SOXS", "effective_status": "rejected"}]});
        let t = ideas(&i, Some("paper"));
        assert!(
            t.contains("NVDA") && !t.contains("SOXS") && t.contains("only your own submit"),
            "{t}"
        );
        assert!(ideas(&json!({"ideas": []}), Some("paper")).contains("None right now"));
    }

    #[test]
    fn long_lists_are_bounded_by_rows_and_cut_on_a_line_so_markup_stays_whole() {
        let rows: Vec<Value> = (0..120)
            .map(|i| json!({"instrument_id": format!("SYM{i}.US"), "side": "buy", "qty": "10", "origin": "BOT", "status": "filled", "filled_qty": "10", "avg_fill_px": "123.45"}))
            .collect();
        let t = orders(&Value::Array(rows), Some("paper"));
        assert!(t.chars().count() <= MAX_TEXT);
        assert!(t.contains("and 80 more"), "{t}");
        assert_eq!(t.matches("<code>").count(), t.matches("</code>").count());
        // The cut itself never splits an element.
        let long: String = (0..200)
            .map(|i| format!("• <code>row{i}</code> text\n"))
            .collect();
        let c = cap(long);
        assert!(c.chars().count() <= MAX_TEXT && c.ends_with('…'));
        assert_eq!(c.matches("<code>").count(), c.matches("</code>").count());
    }

    #[test]
    fn the_startup_line_never_says_nothing_is_firing_while_a_source_is_unknown() {
        let e = Entry::unknown_for_test("check:protection", 3);
        let t = startup("abc", None, &[], &[&e]);
        assert!(
            !t.contains("Nothing is firing") && t.contains("Could not check 1: protection"),
            "{t}"
        );
        assert!(startup("abc", None, &[], &[]).contains("Nothing is firing"));
    }

    #[test]
    fn status_never_says_nothing_is_firing_while_a_source_is_unknown() {
        let e = Entry::unknown_for_test("check:protection", 3);
        let t = status(None, None, None, &[], &[&e]);
        assert!(
            !t.contains("Nothing is firing") && t.contains("Could not check 1: protection"),
            "{t}"
        );
        assert!(status(None, None, None, &[], &[]).contains("Nothing is firing"));
    }

    #[test]
    fn a_take_on_a_wave_names_its_pages() {
        let r = serde_json::json!({
            "id": 9, "model": "claude-opus-5-5",
            "event_title": "CBRS GAP DOWN 10.8% AT THE OPEN",
            "wave_symbols": ["CBRS", "CRDO", "ALAB"],
            "output": {"take": "Market-wide.", "confirms": [], "undoes": []}
        });
        let t = watch_review(&r, None);
        assert!(t.contains("one take on 3 pages: CBRS, CRDO, ALAB"), "{t}");
        let one = serde_json::json!({
            "id": 9, "event_title": "NVDA GAP DOWN", "wave_symbols": ["NVDA"],
            "output": {"take": "x"}
        });
        assert!(!watch_review(&one, None).contains("one take on"));
    }
}
