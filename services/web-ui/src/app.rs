use dioxus::prelude::*;

use crate::components::StyledDemoButton;

#[component]
pub fn App() -> Element {
    rsx! {
        document::Stylesheet { href: asset!("/assets/tailwind.css") }
        div { id: "app-root",
            h1 { "Capybara" }
            p { "web-ui is alive" }
            StyledDemoButton {}
        }
    }
}
