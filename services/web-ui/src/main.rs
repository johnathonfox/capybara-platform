mod api;
mod app;
mod auth;
mod components;
mod screens;
#[cfg(feature = "server")]
mod server;

use app::App;

fn main() {
    // Dioxus decides web vs server at build time via the enabled feature.
    dioxus::launch(App);
}
