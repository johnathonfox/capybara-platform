//! Admin settings (DECISIONS 26; operator request 2026-10-24: "an admin
//! toggle to turn off the daily analysis of the scanner/ideas"): operational
//! switches an admin flips in the web UI, which core-api stores with their
//! history (who, when, old and new). A setting may only narrow what the env
//! and overlay values arm, or choose among options they arm; it never arms
//! anything, and none sits in an order path (principles 1 and 2). An unset
//! key reads as its default.
//!
//! This module is the wire format and the allow-list, shared by core-api,
//! idea-scout and web-ui. Same additive-only rule as `ws`.

use serde::{Deserialize, Serialize};

/// The daily idea scan (idea-scout's scheduled scan, and the committee's
/// grading of the ideas it posts): [`idea_daily_scan::ON`] by default, or
/// [`idea_daily_scan::PAUSED`]. Paused, no scan runs, core-api refuses scan
/// candidates and holds unanalysed scan ideas, and the operator's own
/// Analyze requests still run.
pub const IDEA_DAILY_SCAN: &str = "idea_daily_scan";

/// The values of [`IDEA_DAILY_SCAN`].
pub mod idea_daily_scan {
    pub const ON: &str = "on";
    pub const PAUSED: &str = "paused";
}

/// A setting core-api accepts: its key, the values it takes, and what an
/// unset key reads as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Known {
    pub key: &'static str,
    pub values: &'static [&'static str],
    pub default: &'static str,
}

/// Every setting core-api accepts. A key outside this list is refused
/// ([`refusal::UNKNOWN_KEY`]), and a value outside its key's `values` too
/// ([`refusal::BAD_VALUE`]).
pub const KNOWN: &[Known] = &[Known {
    key: IDEA_DAILY_SCAN,
    values: &[idea_daily_scan::ON, idea_daily_scan::PAUSED],
    default: idea_daily_scan::ON,
}];

/// The known setting `key` names, if any.
pub fn known(key: &str) -> Option<&'static Known> {
    KNOWN.iter().find(|k| k.key == key)
}

impl Known {
    /// Whether `value` is one this setting takes.
    pub fn accepts(&self, value: &str) -> bool {
        self.values.contains(&value)
    }
}

/// [`SettingView::source`].
pub mod source {
    /// No admin has set it: the value is the default.
    pub const DEFAULT: &str = "default";
    /// An admin set it.
    pub const ADMIN: &str = "admin";
}

/// Why a change was refused (`error` of a 4xx).
pub mod refusal {
    /// 404: not a key in [`KNOWN`](super::KNOWN).
    pub const UNKNOWN_KEY: &str = "unknown_setting";
    /// 422: not a value the key takes.
    pub const BAD_VALUE: &str = "bad_value";
    /// 409 from `POST /ideas/candidates`: the daily idea scan is paused
    /// ([`IDEA_DAILY_SCAN`](super::IDEA_DAILY_SCAN)). idea-scout reads it as
    /// a paused day, not a failed attempt.
    pub const SCAN_PAUSED: &str = "scan_paused";
}

/// `GET /settings/{key}` (any signed-in caller, the service principal
/// included), and the answer to `POST /settings/{key}` (admin only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingView {
    pub key: String,
    /// The value in force: the stored one, else the default.
    pub value: String,
    pub default: String,
    /// [`source`].
    pub source: String,
    /// Who last set it; `None` while it is the default.
    #[serde(default)]
    pub set_by: Option<String>,
    /// When it was last set, RFC 3339; `None` while it is the default.
    #[serde(default)]
    pub set_at: Option<String>,
    /// On the answer to a change only: whether the value changed (setting
    /// the value already in force records nothing).
    #[serde(default)]
    pub changed: Option<bool>,
}

/// `POST /settings/{key}`'s body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetSetting {
    pub value: String,
}

/// One change, newest first in `GET /settings/{key}/history` (admin only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingChange {
    pub id: i64,
    pub key: String,
    /// The value in force before: the stored one, else the default.
    pub value_old: String,
    pub value_new: String,
    pub changed_by: String,
    /// RFC 3339.
    pub changed_at: String,
}

/// `GET /settings/{key}/history`'s body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingHistory {
    pub key: String,
    pub changes: Vec<SettingChange>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_daily_scan_setting_is_known_on_by_default_and_takes_two_values() {
        let k = known(IDEA_DAILY_SCAN).unwrap();
        assert_eq!(k.default, idea_daily_scan::ON);
        assert!(k.accepts(idea_daily_scan::ON) && k.accepts(idea_daily_scan::PAUSED));
        assert!(!k.accepts("off") && !k.accepts("Paused") && !k.accepts(""));
        assert!(known("idea_daily_scan ").is_none() && known("unknown").is_none());
    }

    #[test]
    fn every_known_default_is_one_of_its_values_and_keys_are_unique() {
        for k in KNOWN {
            assert!(k.accepts(k.default), "{}", k.key);
            assert_eq!(KNOWN.iter().filter(|o| o.key == k.key).count(), 1);
        }
    }

    #[test]
    fn a_view_without_the_optional_fields_decodes_and_a_body_refuses_extras() {
        let v: SettingView = serde_json::from_str(
            r#"{"key":"idea_daily_scan","value":"on","default":"on","source":"default"}"#,
        )
        .unwrap();
        assert_eq!((v.set_by, v.set_at, v.changed), (None, None, None));
        assert!(serde_json::from_str::<SetSetting>(r#"{"value":"paused","by":"x"}"#).is_err());
        assert_eq!(
            serde_json::from_str::<SetSetting>(r#"{"value":"paused"}"#)
                .unwrap()
                .value,
            "paused"
        );
    }
}
