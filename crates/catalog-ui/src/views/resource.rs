//! A resource's page: properties with provenance, owners and why, freshness,
//! links in and out.

use std::collections::BTreeMap;

use catalog_proto::v1::{Link, OwnershipPath, Resource};
use web_sys::Element;

use crate::app;
use crate::dom::{self, El, el};
use crate::format;
use crate::router::Route;
use crate::views::{kind_badge, link, loading, now_ms, problem, ref_link};

/// Shows resource `r` in `main`.
pub fn show(main: &Element, org: String, r: String) {
    dom::replace(main, el("div").class("page").child(loading()));
    let generation = app::generation();
    let main = main.clone();
    wasm_bindgen_futures::spawn_local(async move {
        let resource = crate::api::get(&org, &r).await;
        let owners = crate::api::who_owns(&org, &r).await;
        let around = crate::api::context(&org, std::slice::from_ref(&r), 1, 200).await;
        if !app::still_current(generation) {
            return;
        }
        let resource = match resource {
            Ok(res) => res,
            Err(e) => {
                let msg = if e.code == crate::grpc_web::Status::NOT_FOUND {
                    format!("{r} doesn't exist, or you can't see it.")
                } else {
                    app::failed(&e)
                };
                dom::replace(&main, el("div").class("page").child(problem(&msg)));
                return;
            }
        };
        let paths = owners.unwrap_or_default();
        let links = around.map(|(_, l, _)| l).unwrap_or_default();
        dom::replace(&main, page(&org, &resource, &paths, &links));
    });
}

fn page(org: &str, r: &Resource, paths: &[OwnershipPath], links: &[Link]) -> El {
    let title = if r.title.is_empty() {
        r.r#ref.clone()
    } else {
        r.title.clone()
    };
    el("div")
        .class("page resource")
        .child(
            el("div")
                .class("resource-head")
                .child(kind_badge(&r.kind))
                .child(el("h1").text(&title))
                .child(el("code").class("ref").text(&r.r#ref)),
        )
        .child(
            el("p").child(
                link(
                    &Route::Graph {
                        org: org.to_owned(),
                        focus: vec![r.r#ref.clone()],
                        depth: 2,
                    },
                    "Open in graph",
                )
                .class("button"),
            ),
        )
        .child(section("Owners", owners(org, r, paths)))
        .child(section("Properties", properties(r)))
        .child(section("Links", link_groups(org, &r.r#ref, links)))
        .child(section("Sources", freshness(r)))
}

fn section(title: &str, body: El) -> El {
    el("section").child(el("h2").text(title)).child(body)
}

fn owners(org: &str, r: &Resource, paths: &[OwnershipPath]) -> El {
    if paths.is_empty() {
        return el("p").class("muted").text(if r.owners.is_empty() {
            "No owner: nothing links this resource to a team."
        } else {
            "Owned, but you can't see how."
        });
    }
    el("ul").class("paths").children(paths.iter().map(|p| {
        let mut li = el("li");
        for (i, step) in p.steps.iter().enumerate() {
            if i > 0 {
                li = li.child(el("span").class("via").text(&format!(" → {} → ", step.via)));
            }
            li = if step.hidden {
                li.child(el("span").class("muted").text("(hidden)"))
            } else {
                li.child(ref_link(org, &step.r#ref))
            };
        }
        li
    }))
}

fn properties(r: &Resource) -> El {
    let props: BTreeMap<String, String> = r
        .properties
        .as_ref()
        .map(|s| {
            s.fields
                .iter()
                .map(|(k, v)| (k.clone(), format::value(v)))
                .collect()
        })
        .unwrap_or_default();
    if props.is_empty() && r.redacted.is_empty() {
        return el("p").class("muted").text("No properties.");
    }
    let rows = props.iter().map(|(k, v)| {
        el("tr")
            .child(el("th").attr("scope", "row").text(k))
            .child(el("td").text(v))
            .child(
                el("td")
                    .class("muted")
                    .text(r.provenance.get(k).map_or("", String::as_str)),
            )
    });
    let hidden = r.redacted.iter().map(|k| {
        el("tr")
            .child(el("th").attr("scope", "row").text(k))
            .child(el("td").class("muted").text("hidden"))
            .child(el("td"))
    });
    el("table")
        .class("props")
        .child(
            el("thead").child(
                el("tr")
                    .child(el("th").attr("scope", "col").text("Property"))
                    .child(el("th").attr("scope", "col").text("Value"))
                    .child(el("th").attr("scope", "col").text("Source")),
            ),
        )
        .child(el("tbody").children(rows).children(hidden))
}

fn link_groups(org: &str, me: &str, links: &[Link]) -> El {
    let mut out: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut inc: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for l in links {
        if l.from == me {
            out.entry(&l.name).or_default().push(&l.to);
        } else if l.to == me {
            inc.entry(&l.name).or_default().push(&l.from);
        }
    }
    if out.is_empty() && inc.is_empty() {
        return el("p").class("muted").text("No links you can see.");
    }
    let group = |label: String, refs: &Vec<&str>| {
        el("div")
            .class("link-group")
            .child(el("h3").text(&label))
            .child(el("ul").children(refs.iter().map(|r| el("li").child(ref_link(org, r)))))
    };
    el("div")
        .class("links")
        .children(out.iter().map(|(n, refs)| group(format!("{n} →"), refs)))
        .children(inc.iter().map(|(n, refs)| group(format!("← {n}"), refs)))
}

fn freshness(r: &Resource) -> El {
    if r.freshness.is_empty() {
        return el("p")
            .class("muted")
            .text("No source reports this resource.");
    }
    let now = now_ms();
    let mut sources: Vec<_> = r.freshness.iter().collect();
    sources.sort_by(|a, b| a.0.cmp(b.0));
    el("ul")
        .class("sources")
        .children(sources.into_iter().map(|(source, f)| {
            let seen = f
                .last_seen_at
                .as_ref()
                .map(|t| format::ago(t, now))
                .unwrap_or_default();
            el("li")
                .child(el("strong").text(source))
                .text(&format!(" — last seen {seen}"))
                .child(if f.stale {
                    el("span").class("stale").text(" · stale")
                } else {
                    el("span")
                })
        }))
}
