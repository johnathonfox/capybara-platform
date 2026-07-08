//! THE strategy-spec interpreter. `bot-runtime` (live/paper) and
//! `tools/backtester` share this crate — interpretation logic is never
//! forked, which is what makes "one spec, three environments" enforceable
//! by the compiler. Built in phase 3.
