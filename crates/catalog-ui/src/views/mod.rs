//! The screens, and pieces they share.

pub mod graph;
pub mod resource;
pub mod search;

use wasm_bindgen::JsCast;
use web_sys::MouseEvent;

use crate::dom::{El, el};
use crate::format;
use crate::router::Route;

/// A link to a route. A plain click navigates in the app; a click with a
/// modifier (new tab, new window) is left to the browser.
pub fn link(route: &Route, label: &str) -> El {
    let target = route.clone();
    el("a")
        .attr("href", &route.href())
        .text(label)
        .on("click", move |e| {
            if let Some(m) = e.dyn_ref::<MouseEvent>()
                && (m.ctrl_key() || m.meta_key() || m.shift_key() || m.alt_key() || m.button() != 0)
            {
                return;
            }
            e.prevent_default();
            crate::app::go(target.clone());
        })
}

/// A link to a resource's page, labelled with its ref.
pub fn ref_link(org: &str, r: &str) -> El {
    link(&crate::router::resource(org, r), r)
}

/// A kind badge, coloured per kind.
pub fn kind_badge(kind: &str) -> El {
    el("span")
        .class("kind")
        .attr("style", &format!("--hue:{}", format::hue(kind)))
        .text(kind)
}

/// "Loading…".
pub fn loading() -> El {
    el("p")
        .class("muted")
        .attr("role", "status")
        .text("Loading…")
}

/// An error message.
pub fn problem(message: &str) -> El {
    el("p").class("problem").attr("role", "alert").text(message)
}

/// Milliseconds since the epoch.
pub fn now_ms() -> f64 {
    js_sys::Date::now()
}
