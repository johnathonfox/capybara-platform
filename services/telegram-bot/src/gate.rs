//! The sender gate: the one check every update passes before anything is
//! parsed. A message is admitted when it comes from the operator's Telegram
//! user id, in a private chat, and is not a forward; a callback query when
//! its sender is the operator. Everything else is dropped, counted, and
//! never answered.
//!
//! Why each check: Telegram sets `from.id` itself (it cannot be forged over
//! long polling), but a message sent on behalf of a chat carries a fake
//! sender user, and in a group any member can issue commands; a private chat
//! is the only place the sender is the person. A forwarded message carries
//! someone else's text under the operator's id, so it is not a command
//! either. Callback data is never authorisation: a client can press a button
//! with any data it likes, so the sender check applies to callbacks too.
//! One id, not a list: principle 9.

use teloxide::types::{CallbackQuery, ChatMemberUpdated, Message, UserId};

#[derive(Clone, Debug)]
pub struct Gate {
    operator: Option<UserId>,
}

impl Gate {
    /// A non-positive id is not a Telegram user id and admits nobody.
    pub fn new(operator_user_id: Option<i64>) -> Self {
        Self {
            operator: operator_user_id
                .filter(|id| *id > 0)
                .map(|id| UserId(id as u64)),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.operator.is_none()
    }

    /// The pure rule, on primitives so it is testable without building
    /// Telegram types by hand.
    pub fn admits(&self, from: Option<UserId>, private_chat: bool, forwarded: bool) -> bool {
        private_chat && !forwarded && from.is_some() && from == self.operator
    }

    pub fn message(&self, msg: &Message) -> bool {
        self.admits(
            msg.from.as_ref().map(|u| u.id),
            msg.chat.is_private(),
            msg.forward_origin().is_some(),
        )
    }

    pub fn callback(&self, q: &CallbackQuery) -> bool {
        Some(q.from.id) == self.operator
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
    fn only_the_operator_in_a_private_chat_unforwarded_is_admitted() {
        let g = Gate::new(Some(7));
        assert!(g.admits(Some(UserId(7)), true, false));
        assert!(
            !g.admits(Some(UserId(7)), false, false),
            "a group is never admitted"
        );
        assert!(
            !g.admits(Some(UserId(7)), true, true),
            "a forward is not a command"
        );
        assert!(!g.admits(Some(UserId(8)), true, false));
        assert!(!g.admits(None, true, false), "no sender, no entry");
    }

    #[test]
    fn a_non_positive_or_missing_id_admits_nobody() {
        for id in [None, Some(0), Some(-1)] {
            let g = Gate::new(id);
            assert!(g.is_empty());
            assert!(!g.admits(Some(UserId(0)), true, false));
            assert!(!g.admits(Some(UserId(1)), true, false));
        }
    }
}
