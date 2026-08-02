//! **Renders an rsx tree to HTML in a host test** — the thing T-BL1 said
//! nothing in this repository did.
//!
//! # Why this was the largest coverage gap
//!
//! Every UI safety property on the order path — the confirm row only appearing
//! on the armed instrument, the confirm quoting the *snapshotted* ledger figure
//! rather than the live cell, outcomes never auto-dismissing, per-row keys,
//! `can_act` hiding every mutating control, the retry control's wiring — was
//! **review-verified only**. Live paper runs drove them through a real browser,
//! which proves they worked on the day; nothing stopped the next edit from
//! breaking them silently.
//!
//! # How it works
//!
//! `dioxus_ssr` renders a `VirtualDom` to a string, and `VirtualDom` runs fine
//! off a browser. The one wrinkle is that most components here take
//! `ReadSignal` props, and a `Signal` cannot be created outside a Dioxus
//! runtime — so a test cannot build those props directly. [`render`] takes a
//! component whose props are **plain values**, which lets each test define a
//! tiny wrapper that creates the signals *inside* a component and passes them
//! down. See `crate::components::positions_panel`'s tests for the pattern.
//!
//! # What this reaches, and what it does not
//!
//! **Reaches:** anything decided by props and pure functions — which is most of
//! this crate, because the screens deliberately push decisions into
//! `crate::trading::action`, `crate::order::state` and friends. That is the
//! whole order-path panel.
//!
//! **Does not reach**, and no test here should pretend otherwise:
//!
//! - **Event handlers.** Nothing here clicks anything. A rendered `disabled`
//!   attribute is evidence the control *looks* disabled, never that the guard
//!   behind it holds — those guards are unit-tested at
//!   `action::{arm, begin, settle}`, which is where they actually live.
//! - **`use_resource` / server functions.** A `#[server]` function called from
//!   a test would try to run its proxy body with no request context. A
//!   component that fetches its own data is testable here only after the
//!   fetched value is lifted into a prop.
//! - **A protected route's actual screen.** [`render_route`] on anything under
//!   `RequireAuth` reaches only the guard's "Loading…" shell: the guard's
//!   `use_resource(current_user)` cannot resolve in a test, so the `Outlet`
//!   never mounts. Screens behind the guard are testable by rendering their
//!   *components* with plain props (the positions panel does this), not by
//!   routing to them.
//! - **Hydration.** This is a server-side render only. The Dioxus 0.7.9
//!   hydration bug that left every authed route non-interactive
//!   (`crate::auth::RequireAuth`'s doc) would not be caught here.
//!
//! Being explicit about the third one matters: a green suite here is **not**
//! evidence a page works in a browser, and the standing live-paper rule in
//! CLAUDE.md is unchanged by anything in this module.
//!
//! # Cost
//!
//! None to the shipped build. `dioxus-ssr` and `dioxus-history` are already in
//! the `wasm32-unknown-unknown` normal dependency graph via
//! `dioxus/fullstack` and `dioxus/router`; the dev-dependency entries only
//! make them nameable from test code.

use dioxus::prelude::*;
use dioxus_core::Properties;

/// Render `component` with `props` to HTML.
///
/// `props` are plain values, never signals — see the module doc.
pub fn render<P: Properties + Clone + 'static>(component: fn(P) -> Element, props: P) -> String {
    let mut dom = VirtualDom::new_with_props(component, props);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

/// Render a component that takes **no** props (a route component).
///
/// Note the extra requirement this carries: a route component may call hooks
/// that need ambient context — `use_navigator` needs a `Router`, for instance
/// — and this helper provides none. A component that panics here is telling
/// you it is not renderable in isolation, which is itself worth knowing.
pub fn render_root(component: fn() -> Element) -> String {
    let mut dom = VirtualDom::new(component);
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

/// Render a route component **inside a `Router`**, seeded to `path`.
///
/// Needed by any screen that calls `use_navigator` or renders a `Link` — both
/// panic outside a `Router`, which is a real constraint on what "render this
/// component in isolation" can mean here. Uses `MemoryHistory` so no browser
/// is involved.
///
/// Renders whatever route `path` resolves to under `crate::app::Route`, so the
/// caller is choosing a *route*, not a component. That is a fair trade: it is
/// also what the application does.
pub fn render_route(path: &str) -> String {
    use crate::app::Route;
    use dioxus_router::components::Router;

    let path = path.to_string();
    let mut dom = VirtualDom::new_with_props(
        |props: RouteHarnessProps| {
            let path = props.path.clone();
            // 0.7.9 takes history from context, not from `RouterConfig`.
            use_hook(move || {
                provide_context(
                    std::rc::Rc::new(dioxus_history::MemoryHistory::with_initial_path(
                        path.clone(),
                    )) as std::rc::Rc<dyn dioxus_history::History>,
                )
            });
            rsx! { Router::<Route> {} }
        },
        RouteHarnessProps { path },
    );
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

#[derive(Props, Clone, PartialEq)]
pub struct RouteHarnessProps {
    pub path: String,
}

/// Drive a `VirtualDom` until nothing further happens: diff, then run queued
/// effects, repeatedly.
///
/// One pass is not enough. `render_immediate` only *queues* effects
/// (`Runtime::finish_render`), and `process_events` only runs them once no
/// scope is still dirty — and an effect can itself dirty a scope. Looping is
/// what makes "set a signal, then observe what the component did" reliable.
/// Bounded rather than `while`, so a genuine render loop fails the test
/// instead of hanging it.
pub fn settle(dom: &mut VirtualDom) {
    for _ in 0..16 {
        // `process_events` BEFORE the render as well as after: it is what
        // drains the effect queue, and it returns early while any scope is
        // still dirty. Rendering first consumed the dirty flag, so the
        // trailing call had nothing left to tell it an effect was pending.
        dom.process_events();
        let _ = dom.render_immediate_to_vec();
        dom.process_events();
    }
}

/// Count non-overlapping occurrences of `needle` in `haystack`.
///
/// Used for "exactly one confirm row rendered", where the difference between
/// one and two is the entire property under test.
pub fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}
