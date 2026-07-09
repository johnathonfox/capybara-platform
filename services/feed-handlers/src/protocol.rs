//! Alpaca market-data v2 stream control messages. The stream speaks JSON text
//! only — it silently ignores binary frames (LESSONS §2) — so these are built
//! as JSON strings and sent as `Message::Text`.

use serde::Serialize;

/// The `auth` control message. Sent as the first frame after connect.
#[derive(Serialize)]
struct Auth<'a> {
    action: &'a str,
    key: &'a str,
    secret: &'a str,
}

/// The `subscribe` control message for trade streams.
#[derive(Serialize)]
struct Subscribe<'a> {
    action: &'a str,
    trades: &'a [String],
}

/// Build the JSON auth frame. Keys are interpolated as data, never logged.
pub fn auth_message(key: &str, secret: &str) -> String {
    serde_json::to_string(&Auth {
        action: "auth",
        key,
        secret,
    })
    .expect("auth serializes")
}

/// Build the JSON subscribe frame demanding `trades` symbols. This is the full
/// demanded set — re-sent verbatim after every reconnect.
pub fn subscribe_message(trades: &[String]) -> String {
    serde_json::to_string(&Subscribe {
        action: "subscribe",
        trades,
    })
    .expect("subscribe serializes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn auth_message_is_well_formed_json_text() {
        let v: Value = serde_json::from_str(&auth_message("KID", "SECRET")).unwrap();
        assert_eq!(v["action"], "auth");
        assert_eq!(v["key"], "KID");
        assert_eq!(v["secret"], "SECRET");
    }

    #[test]
    fn subscribe_message_lists_the_full_demanded_set() {
        let symbols = vec!["AAPL".to_string(), "SPY".to_string()];
        let v: Value = serde_json::from_str(&subscribe_message(&symbols)).unwrap();
        assert_eq!(v["action"], "subscribe");
        assert_eq!(v["trades"], serde_json::json!(["AAPL", "SPY"]));
    }
}
