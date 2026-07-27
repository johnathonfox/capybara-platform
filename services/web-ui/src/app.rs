use dioxus::prelude::*;

#[component]
pub fn App() -> Element {
    rsx! {
        div { id: "app-root",
            h1 { "Capybara" }
            p { "web-ui is alive" }
        }
    }
}
