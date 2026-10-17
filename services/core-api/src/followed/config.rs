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
}

impl FollowedConfig {
    pub fn from_env() -> Self {
        Self {
            cap: common::config::env_parse("FOLLOWED_EQUITIES_CAP", 20),
        }
    }
}
