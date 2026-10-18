//! Followed-equity knobs, read from env with defaults.

/// The search's default and largest page.
pub const SEARCH_DEFAULT_LIMIT: u32 = 20;
pub const SEARCH_MAX_LIMIT: u32 = 50;

#[derive(Debug, Clone, PartialEq)]
pub struct FollowedConfig {
    /// The most equities the set may hold (DECISIONS 23, D3). Load on the
    /// one SIP socket, the reconnect backfill and the consolidator's
    /// checkpoint all grow with it; raising it is a config change after a
    /// paper measurement.
    pub cap: u32,
    /// `BOT_FOLLOWED_EQUITIES` (DECISIONS 23, D5): whether a bot may trade
    /// a followed equity. One reading for both places that ask: the order
    /// path lets the service principal open one (#261), and activation
    /// stops holding back a version that trades one (#258). Off in base, on
    /// only in the paper host's overlay (`check_overlay_policy.py`).
    pub bot_followed_equities: bool,
}

impl FollowedConfig {
    pub fn from_env() -> Self {
        Self {
            cap: common::config::env_parse("FOLLOWED_EQUITIES_CAP", 20),
            bot_followed_equities: common::config::env_parse("BOT_FOLLOWED_EQUITIES", false),
        }
    }
}
