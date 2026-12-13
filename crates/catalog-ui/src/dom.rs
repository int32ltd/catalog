//! A small element builder over `web-sys`:
//! `el("a").attr("href", "/").class("x").text("Home").on("click", |e| …)`.
//!
//! Event handlers are handed to the browser's garbage collector
//! (`Closure::into_js_value`, with `wasm-bindgen --weak-refs`), so they are
//! freed with the elements they belong to and need no bookkeeping here.

use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::Closure;
use web_sys::{Document, Element, Event, Node};

const SVG_NS: &str = "http://www.w3.org/2000/svg";

/// The page's document.
pub fn document() -> Document {
    web_sys::window()
        .and_then(|w| w.document())
        .expect("a document")
}

/// An element being built.
pub struct El(Element);

/// A new HTML element.
pub fn el(tag: &str) -> El {
    El(document().create_element(tag).expect("create element"))
}

/// A new SVG element.
pub fn svg(tag: &str) -> El {
    El(document()
        .create_element_ns(Some(SVG_NS), tag)
        .expect("create SVG element"))
}

/// A text node.
pub fn text(s: &str) -> Node {
    document().create_text_node(s).into()
}

impl El {
    /// Sets an attribute.
    pub fn attr(self, name: &str, value: &str) -> Self {
        let _ = self.0.set_attribute(name, value);
        self
    }

    /// Sets the class attribute.
    pub fn class(self, c: &str) -> Self {
        self.attr("class", c)
    }

    /// Appends text.
    pub fn text(self, s: &str) -> Self {
        let _ = self.0.append_child(&text(s));
        self
    }

    /// Appends a child.
    pub fn child(self, c: impl Into<Node>) -> Self {
        let _ = self.0.append_child(&c.into());
        self
    }

    /// Appends children.
    pub fn children<N: Into<Node>>(self, cs: impl IntoIterator<Item = N>) -> Self {
        for c in cs {
            let _ = self.0.append_child(&c.into());
        }
        self
    }

    /// Adds an event handler.
    pub fn on(self, event: &str, f: impl FnMut(Event) + 'static) -> Self {
        listen(&self.0, event, f);
        self
    }

    /// The element.
    pub fn element(&self) -> &Element {
        &self.0
    }

    /// The element, finished.
    pub fn build(self) -> Element {
        self.0
    }
}

impl From<El> for Node {
    fn from(e: El) -> Node {
        e.0.into()
    }
}

/// Adds an event handler to any element.
pub fn listen(target: &web_sys::EventTarget, event: &str, f: impl FnMut(Event) + 'static) {
    let f = Closure::<dyn FnMut(Event)>::new(f).into_js_value();
    let _ = target.add_event_listener_with_callback(event, f.unchecked_ref());
}

/// Replaces an element's children with one node.
pub fn replace(parent: &Element, child: impl Into<Node>) {
    parent.set_text_content(None);
    let _ = parent.append_child(&child.into());
}

/// The value of an `<input>` or `<select>` by id, or empty.
pub fn value(id: &str) -> String {
    let Some(e) = document().get_element_by_id(id) else {
        return String::new();
    };
    if let Some(i) = e.dyn_ref::<web_sys::HtmlInputElement>() {
        i.value()
    } else if let Some(s) = e.dyn_ref::<web_sys::HtmlSelectElement>() {
        s.value()
    } else {
        String::new()
    }
}
