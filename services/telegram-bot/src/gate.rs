//! The sender gate: the one check every update passes before anything is
//! parsed. A message is admitted when it comes from an allowed Telegram user
//! id AND in a private chat; a callback query when its sender is allowed.
//! Everything else is dropped, counted, and never answered.
//!
//! Why both checks: Telegram sets `from.id` itself (it cannot be forged over
//! long polling), but a message sent on behalf of a chat carries a fake
//! sender user, and in a group any member can issue commands; a private chat
//! is the only place the sender is the person. Callback data is never
//! authorisation: a client can press a button with any data it likes, so
//! the sender check applies to callbacks too.

use std::collections::HashSet;

use teloxide::types::{CallbackQuery, ChatMemberUpdated, Message, UserId};

#[derive(Clone, Debug)]
pub struct Allowlist(HashSet<UserId>);

impl Allowlist {
    pub fn new(ids: &[i64]) -> Self {
        Self(
            ids.iter()
                .filter(|id| **id > 0)
                .map(|id| UserId(*id as u64))
                .collect(),
        )
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The pure rule, on primitives so it is testable without building
    /// Telegram types by hand.
    pub fn admits(&self, from: Option<UserId>, private_chat: bool) -> bool {
        private_chat && from.is_some_and(|u| self.0.contains(&u))
    }

    pub fn message(&self, msg: &Message) -> bool {
        self.admits(msg.from.as_ref().map(|u| u.id), msg.chat.is_private())
    }

    pub fn callback(&self, q: &CallbackQuery) -> bool {
        self.0.contains(&q.from.id)
    }
}

/// The bot was added to, or is a member of, a chat that is not private: it
/// should leave. A private-chat status change (the operator blocked or
/// unblocked it) is not a reason to do anything.
pub fn should_leave(upd: &ChatMemberUpdated) -> bool {
    !upd.chat.is_private()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_allowed_sender_in_a_private_chat_is_admitted() {
        let a = Allowlist::new(&[7, -1, 0]);
        assert!(a.admits(Some(UserId(7)), true));
        assert!(
            !a.admits(Some(UserId(7)), false),
            "a group is never admitted"
        );
        assert!(!a.admits(Some(UserId(8)), true));
        assert!(!a.admits(None, true), "no sender, no entry");
        // Non-positive ids are not Telegram user ids and never admit anyone.
        assert!(!a.admits(Some(UserId(0)), true));
    }

    #[test]
    fn an_empty_allowlist_admits_nobody() {
        let a = Allowlist::new(&[]);
        assert!(a.is_empty());
        assert!(!a.admits(Some(UserId(1)), true));
    }
}
