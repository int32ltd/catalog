//! Search: query, kind filter, results.

use catalog_proto::v1::Resource;
use web_sys::Element;

use crate::app;
use crate::dom::{self, El, el};
use crate::router::Route;
use crate::views::{kind_badge, link, loading, problem, ref_link};

/// Shows search for `q` (and `kind`) in `main`.
pub fn show(main: &Element, org: String, q: String, kind: String) {
    let results = el("section")
        .class("results")
        .attr("aria-live", "polite")
        .build();
    let form_org = org.clone();
    let form = el("form")
        .class("search")
        .attr("role", "search")
        .on("submit", move |e| {
            e.prevent_default();
            app::go(Route::Search {
                org: form_org.clone(),
                q: dom::value("q"),
                kind: dom::value("kind"),
            });
        })
        .child(
            el("input")
                .attr("id", "q")
                .attr("type", "search")
                .attr("value", &q)
                .attr("placeholder", "checkout, \"payments team\", -legacy")
                .attr("aria-label", "Search"),
        )
        .child(
            el("input")
                .attr("id", "kind")
                .attr("type", "text")
                .attr("value", &kind)
                .attr("placeholder", "kind (any)")
                .attr("aria-label", "Kind")
                .attr("size", "14"),
        )
        .child(el("button").attr("type", "submit").text("Search"));
    dom::replace(
        main,
        el("div")
            .class("page")
            .child(el("h1").text("Search"))
            .child(form)
            .child(results.clone()),
    );
    // The API searches by text only: with none, show where to start.
    if q.trim().is_empty() {
        dom::replace(&results, start(&org));
        return;
    }
    let generation = app::generation();
    dom::replace(&results, loading());
    wasm_bindgen_futures::spawn_local(async move {
        let found = crate::api::search(&org, &q, &kind).await;
        if !app::still_current(generation) {
            return;
        }
        match found {
            Ok(rs) if rs.is_empty() => dom::replace(
                &results,
                el("p")
                    .class("muted")
                    .text(if q.is_empty() && kind.is_empty() {
                        "Nothing in the catalog that you can see yet."
                    } else {
                        "No matches."
                    }),
            ),
            Ok(rs) => {
                let list = el("ol")
                    .class("cards")
                    .children(rs.iter().map(|r| card(&org, r)));
                dom::replace(&results, list);
            }
            Err(e) => dom::replace(&results, problem(&app::failed(&e))),
        }
    });
}

fn start(org: &str) -> El {
    let me = app::session();
    let example = |q: &str| {
        link(
            &Route::Search {
                org: org.to_owned(),
                q: q.to_owned(),
                kind: String::new(),
            },
            q,
        )
    };
    el("div")
        .class("start")
        .child(
            el("p")
                .text("Type a word from a name or an identifier, such as ")
                .child(example("checkout"))
                .text(" or ")
                .child(example("payments"))
                .text(". Search matches whole words; quotes match a phrase, and a leading - excludes a word."),
        )
        .child(
            el("p")
                .text("Or start from yourself: ")
                .child(ref_link(org, &me.user))
                .text(", with your groups and what they own."),
        )
}

fn card(org: &str, r: &Resource) -> El {
    let stale = r.freshness.values().any(|f| f.stale);
    let owners = if r.owners.is_empty() {
        el("span").class("muted").text("no owner")
    } else {
        el("span").children(r.owners.iter().enumerate().map(|(i, o)| {
            let a = ref_link(org, o);
            if i == 0 {
                el("span").child(a)
            } else {
                el("span").text(", ").child(a)
            }
        }))
    };
    let title = if r.title.is_empty() {
        r.r#ref.clone()
    } else {
        r.title.clone()
    };
    el("li")
        .class("card")
        .child(
            el("div")
                .class("card-head")
                .child(kind_badge(&r.kind))
                .child(link(&crate::router::resource(org, &r.r#ref), &title).class("title")),
        )
        .child(
            el("div")
                .class("card-meta")
                .child(el("code").text(&r.r#ref))
                .child(el("span").text(" · owned by "))
                .child(owners)
                .child(if stale {
                    el("span").class("stale").text(" · stale")
                } else {
                    el("span")
                }),
        )
}
