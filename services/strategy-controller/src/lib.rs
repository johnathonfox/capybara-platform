//! The strategy controller (`R-BL6`): reconciles bot-runtime Deployments from
//! the strategy registry, so activating a strategy is enough to make it run.
//!
//! Before this, the active-version pointer selected which VERSION of a strategy
//! ran but never whether it ran at all — a pod that does not exist cannot poll
//! a pointer — so a strategy could be `approved` and `active` in the registry
//! with nothing running and nothing anywhere noticing.
//!
//! The pure decision logic is in [`plan`] and needs no cluster to test; [`k8s`]
//! and [`registry`] are the I/O shells, matching how `spec-engine` and
//! `core_api::submit::protect::plan` are split from their callers.
//!
//! **This is the workspace's first privileged component.** It holds RBAC to
//! create Deployments, which is why [`plan`]'s rules — never delete, only touch
//! what it owns, refuse an unsafe name rather than mangle it — are enforced by
//! the RBAC and the type system, not merely in review.

pub mod k8s;
pub mod plan;
pub mod registry;
