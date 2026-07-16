//! Slice F auth backend: session login with mandatory MFA/TOTP, CSRF
//! double-submit (webhook paths exempt), inbound rate limiting. HTTP-only; no
//! bus/contract change. Sits in front of the D order routes.

pub mod config;
pub mod csrf;
pub mod db;
pub mod http;
pub mod password;
pub mod ratelimit;
pub mod session;
pub mod token;
pub mod totp;
