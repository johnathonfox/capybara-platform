//! Followed equities (DECISIONS 23, #256): the set of `SYM.US` ids outside
//! the instrument registry that the platform streams, stores and measures
//! like registry equities, and the universe search the strategy page uses to
//! find one.
//!
//! core-api owns the set. Following checks the broker's listing (active,
//! tradable, us_equity; unknown fails closed) and a cap; unfollowing is
//! refused while anything still holds the equity. Until #261 ships, a
//! followed equity is not something a bot may open: the order path still
//! refuses a bot's `SYM.US` open (DECISIONS 23).
//!
//! The wire types and the pure "what may be followed" rule live in
//! `contracts::followed`, shared with the web UI.
pub mod config;
pub mod db;
pub mod http;
pub mod rules;

pub use config::FollowedConfig;
pub use http::{router, FollowedState};
