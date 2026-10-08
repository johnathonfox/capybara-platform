//! The one shared `GET /system/health` read (gap #46): provided once by
//! `RequireAuth`, polled every minute, and read by the side nav's System dot
//! and the `/system` screen, so the two always agree.

use dioxus::prelude::*;

use crate::api::SystemHealthView;
use crate::components::ui::Tone;

pub type SystemHealthResource = Resource<Result<SystemHealthView, ServerFnError>>;

pub const SYSTEM_HEALTH_REFRESH_MS: u32 = 60_000;

pub fn provide_system_health() -> SystemHealthResource {
    let tick = crate::components::ui::use_tick(SYSTEM_HEALTH_REFRESH_MS);
    let res = use_resource(move || async move {
        let _ = tick();
        crate::api::system_health().await
    });
    use_context_provider(|| res)
}

/// Only under `RequireAuth`, like `use_capabilities`.
pub fn use_system_health() -> SystemHealthResource {
    use_context()
}

/// The nav dot: `(tone, text)`. Never green unless core-api said `ok`;
/// loading and a failed read are `?`.
pub fn system_dot(view: Option<&Result<SystemHealthView, ServerFnError>>) -> (Tone, String) {
    match view {
        Some(Ok(v)) => match v.overall.as_str() {
            "ok" => (Tone::Good, "System healthy".into()),
            "warn" => (Tone::Warn, "Something needs a look".into()),
            "bad" => (Tone::Bad, "A service is down or out of rotation".into()),
            "unconfigured" => (Tone::Neutral, "Only core-api is checked here".into()),
            other => (Tone::Warn, format!("Unknown health state ({other})")),
        },
        Some(Err(_)) => (Tone::Warn, "Could not check platform health".into()),
        None => (Tone::Neutral, "Checking platform health…".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(overall: &str) -> SystemHealthView {
        SystemHealthView {
            checked_at_ns: 1,
            probe_timeout_ms: 2000,
            overall: overall.into(),
            clock_summary: Default::default(),
            services: vec![],
        }
    }

    #[test]
    fn the_dot_is_green_only_on_ok() {
        assert_eq!(system_dot(Some(&Ok(view("ok")))).0, Tone::Good);
        for o in ["warn", "bad", "unconfigured", "weird"] {
            assert_ne!(system_dot(Some(&Ok(view(o)))).0, Tone::Good, "{o}");
        }
        assert_eq!(system_dot(Some(&Ok(view("bad")))).0, Tone::Bad);
        assert_ne!(
            system_dot(Some(&Err(ServerFnError::new("x")))).0,
            Tone::Good
        );
        assert_ne!(system_dot(None).0, Tone::Good);
    }
}
