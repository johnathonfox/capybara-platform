mod app;
mod components;
use app::App;

fn main() {
    // Dioxus decides web vs server at build time via the enabled feature.
    dioxus::launch(App);
}
