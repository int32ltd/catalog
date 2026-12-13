//! The relationship graph: a force-directed drawing of resources and links
//! around one or more resources, grown by expanding nodes, with a table of
//! the same links for keyboard and screen-reader use.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use catalog_proto::v1::{ContextResource, Link};
use wasm_bindgen::JsCast;
use web_sys::{Element, PointerEvent, WheelEvent};

use crate::app;
use crate::dom::{self, el, svg};
use crate::format;
use crate::layout::{Point, layout};
use crate::router::{self, Route};
use crate::views::{kind_badge, link, loading, problem, ref_link};

const MAX: i32 = 150;

struct Node {
    r: String,
    title: String,
    kind: String,
}

struct Graph {
    org: String,
    focus: Vec<String>,
    depth: u32,
    nodes: Vec<Node>,
    index: HashMap<String, usize>,
    links: Vec<Link>,
    seen: BTreeSet<(String, String, String)>,
    pos: Vec<Point>,
    hidden: BTreeSet<String>,
    selected: Option<usize>,
    truncated: bool,
    /// Centre and scale of the view (layout units per pixel).
    view: (f64, f64, f64),
    drag: Option<(f64, f64, f64, f64)>,
    root: Element,
}

type Shared = Rc<RefCell<Graph>>;

impl Graph {
    fn merge(&mut self, resources: Vec<ContextResource>, links: Vec<Link>) {
        for cr in resources {
            let Some(r) = cr.resource else { continue };
            if self.index.contains_key(&r.r#ref) {
                continue;
            }
            self.index.insert(r.r#ref.clone(), self.nodes.len());
            self.nodes.push(Node {
                title: if r.title.is_empty() {
                    r.r#ref.clone()
                } else {
                    r.title.clone()
                },
                kind: r.kind.clone(),
                r: r.r#ref,
            });
        }
        for l in links {
            if self.index.contains_key(&l.from)
                && self.index.contains_key(&l.to)
                && self
                    .seen
                    .insert((l.from.clone(), l.name.clone(), l.to.clone()))
            {
                self.links.push(l);
            }
        }
    }

    fn relayout(&mut self) {
        let ids: Vec<String> = self.nodes.iter().map(|n| n.r.clone()).collect();
        let edges: Vec<(usize, usize)> = self
            .links
            .iter()
            .map(|l| (self.index[&l.from], self.index[&l.to]))
            .collect();
        let fixed: Vec<Option<Point>> = (0..ids.len()).map(|i| self.pos.get(i).copied()).collect();
        let steps = if self.pos.is_empty() { 300 } else { 120 };
        self.pos = layout(&ids, &edges, &fixed, steps);
    }
}

/// Shows the graph around `focus` in `main`.
pub fn show(main: &Element, org: String, focus: Vec<String>, depth: u32) {
    let root = el("div").class("page graph-page").build();
    dom::replace(main, root.clone());
    if focus.is_empty() {
        dom::replace(
            &root,
            el("p")
                .class("muted")
                .text("Open the graph from a resource's page."),
        );
        return;
    }
    dom::replace(&root, loading());
    let generation = app::generation();
    wasm_bindgen_futures::spawn_local(async move {
        let got = crate::api::context(&org, &focus, depth, MAX).await;
        if !app::still_current(generation) {
            return;
        }
        let (resources, links, truncated) = match got {
            Ok(x) => x,
            Err(e) => {
                dom::replace(&root, problem(&app::failed(&e)));
                return;
            }
        };
        let mut g = Graph {
            org,
            focus,
            depth,
            nodes: Vec::new(),
            index: HashMap::new(),
            links: Vec::new(),
            seen: BTreeSet::new(),
            pos: Vec::new(),
            hidden: BTreeSet::new(),
            selected: None,
            truncated,
            view: (0.0, 0.0, 1.0),
            drag: None,
            root,
        };
        g.merge(resources, links);
        g.relayout();
        g.selected = g.focus.first().and_then(|f| g.index.get(f).copied());
        let shared = Rc::new(RefCell::new(g));
        fit(&shared);
        draw(&shared);
    });
}

/// Centres and scales the view on the drawing.
fn fit(g: &Shared) {
    let mut s = g.borrow_mut();
    if s.pos.is_empty() {
        return;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for p in &s.pos {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    let w = (x1 - x0).max(200.0) + 200.0;
    let h = (y1 - y0).max(200.0) + 160.0;
    // The drawing area is about 1000 × 600 px.
    s.view = (
        (x0 + x1) / 2.0,
        (y0 + y1) / 2.0,
        (w / 1000.0).max(h / 600.0),
    );
}

async fn expand(g: Shared, i: usize) {
    let (org, r) = {
        let s = g.borrow();
        (s.org.clone(), s.nodes[i].r.clone())
    };
    let generation = app::generation();
    let got = crate::api::context(&org, std::slice::from_ref(&r), 1, MAX).await;
    if !app::still_current(generation) {
        return;
    }
    match got {
        Ok((resources, links, truncated)) => {
            {
                let mut s = g.borrow_mut();
                s.merge(resources, links);
                s.truncated |= truncated;
                s.relayout();
                if !s.focus.contains(&r) {
                    s.focus.push(r);
                }
                let route = Route::Graph {
                    org: s.org.clone(),
                    focus: s.focus.clone(),
                    depth: s.depth,
                };
                app::replace_url(&route);
            }
            draw(&g);
        }
        Err(e) => {
            let msg = app::failed(&e);
            let root = g.borrow().root.clone();
            let _ = root.prepend_with_node_1(&problem(&msg).build());
        }
    }
}

fn draw(g: &Shared) {
    let s = g.borrow();
    let names: BTreeSet<&str> = s.links.iter().map(|l| l.name.as_str()).collect();
    let filters = el("fieldset")
        .class("filters")
        .child(el("legend").text("Links"))
        .children(names.iter().map(|name| {
            let name = (*name).to_owned();
            let g2 = g.clone();
            let mut cb = el("input").attr("type", "checkbox").on("change", {
                let name = name.clone();
                move |_| {
                    {
                        let mut s = g2.borrow_mut();
                        if !s.hidden.remove(&name) {
                            s.hidden.insert(name.clone());
                        }
                    }
                    draw(&g2);
                }
            });
            if !s.hidden.contains(&name) {
                cb = cb.attr("checked", "");
            }
            el("label").child(cb).text(&format!(" {name}"))
        }));

    let toolbar = el("div")
        .class("graph-toolbar")
        .child(filters)
        .child(
            el("button")
                .attr("type", "button")
                .text("Fit")
                .on("click", {
                    let g2 = g.clone();
                    move |_| {
                        fit(&g2);
                        draw(&g2);
                    }
                }),
        )
        .child(el("span").class("muted").text(&format!(
            "{} resources, {} links{}",
            s.nodes.len(),
            s.links.len(),
            if s.truncated {
                " (more in reach than shown)"
            } else {
                ""
            }
        )));

    let (cx, cy, scale) = s.view;
    let (w, h) = (1000.0 * scale, 600.0 * scale);
    let mut canvas = svg("svg")
        .class("graph")
        .attr(
            "viewBox",
            &format!("{} {} {} {}", cx - w / 2.0, cy - h / 2.0, w, h),
        )
        .attr("role", "img")
        .attr(
            "aria-label",
            "Relationship graph; the table below lists the same links",
        );
    let marker = svg("defs").child(
        svg("marker")
            .attr("id", "arrow")
            .attr("viewBox", "0 0 10 10")
            .attr("refX", "22")
            .attr("refY", "5")
            .attr("markerWidth", "8")
            .attr("markerHeight", "8")
            .attr("orient", "auto-start-reverse")
            .child(
                svg("path")
                    .attr("d", "M 0 0 L 10 5 L 0 10 z")
                    .class("arrow"),
            ),
    );
    canvas = canvas.child(marker);
    for l in s.links.iter().filter(|l| !s.hidden.contains(&l.name)) {
        let (a, b) = (s.pos[s.index[&l.from]], s.pos[s.index[&l.to]]);
        let selected = s
            .selected
            .is_some_and(|i| s.nodes[i].r == l.from || s.nodes[i].r == l.to);
        canvas = canvas
            .child(
                svg("line")
                    .class(if selected { "edge on" } else { "edge" })
                    .attr("x1", &a.x.to_string())
                    .attr("y1", &a.y.to_string())
                    .attr("x2", &b.x.to_string())
                    .attr("y2", &b.y.to_string())
                    .attr("marker-end", "url(#arrow)"),
            )
            .child(
                svg("text")
                    .class("edge-label")
                    .attr("x", &((a.x + b.x) / 2.0).to_string())
                    .attr("y", &((a.y + b.y) / 2.0 - 4.0).to_string())
                    .text(&l.name),
            );
    }
    for (i, n) in s.nodes.iter().enumerate() {
        let p = s.pos[i];
        let g2 = g.clone();
        let focus = s.focus.contains(&n.r);
        let mut title = n.title.clone();
        if title.chars().count() > 28 {
            title = title.chars().take(27).collect::<String>() + "…";
        }
        let class = match (s.selected == Some(i), focus) {
            (true, _) => "node selected",
            (false, true) => "node focus",
            _ => "node",
        };
        canvas = canvas.child(
            svg("g")
                .class(class)
                .attr("transform", &format!("translate({},{})", p.x, p.y))
                .attr("style", &format!("--hue:{}", format::hue(&n.kind)))
                .on("pointerdown", |e| e.stop_propagation())
                .on("click", move |_| {
                    g2.borrow_mut().selected = Some(i);
                    draw(&g2);
                })
                .child(svg("title").text(&n.r))
                .child(svg("circle").attr("r", "14"))
                .child(
                    svg("text")
                        .class("node-kind")
                        .attr("y", "4")
                        .text(&n.kind.chars().take(2).collect::<String>()),
                )
                .child(svg("text").class("node-label").attr("y", "30").text(&title)),
        );
    }
    let canvas = canvas.build();
    pan_and_zoom(g, &canvas);

    let panel = match s.selected {
        Some(i) => {
            let n = &s.nodes[i];
            let g2 = g.clone();
            el("aside")
                .class("selected-panel")
                .child(kind_badge(&n.kind))
                .child(el("strong").text(&format!(" {}", n.title)))
                .child(el("div").child(el("code").text(&n.r)))
                .child(
                    el("div")
                        .class("actions")
                        .child(link(&router::resource(&s.org, &n.r), "Open page").class("button"))
                        .child(el("button").attr("type", "button").text("Expand").on(
                            "click",
                            move |_| {
                                wasm_bindgen_futures::spawn_local(expand(g2.clone(), i));
                            },
                        )),
                )
        }
        None => el("aside")
            .class("selected-panel muted")
            .text("Select a resource to expand it."),
    };

    let table =
        el("table")
            .class("links-table")
            .child(el("caption").text("Links shown"))
            .child(
                el("thead").child(
                    el("tr")
                        .child(el("th").attr("scope", "col").text("From"))
                        .child(el("th").attr("scope", "col").text("Link"))
                        .child(el("th").attr("scope", "col").text("To")),
                ),
            )
            .child(
                el("tbody").children(s.links.iter().filter(|l| !s.hidden.contains(&l.name)).map(
                    |l| {
                        el("tr")
                            .child(el("td").child(ref_link(&s.org, &l.from)))
                            .child(el("td").text(&l.name))
                            .child(el("td").child(ref_link(&s.org, &l.to)))
                    },
                )),
            );

    let root = s.root.clone();
    drop(s);
    dom::replace(
        &root,
        el("div")
            .child(el("h1").text("Graph"))
            .child(toolbar)
            .child(el("div").class("graph-wrap").child(canvas).child(panel))
            .child(table),
    );
}

fn pan_and_zoom(g: &Shared, canvas: &Element) {
    let g1 = g.clone();
    dom::listen(canvas, "wheel", move |e| {
        let Some(w) = e.dyn_ref::<WheelEvent>() else {
            return;
        };
        e.prevent_default();
        {
            let mut s = g1.borrow_mut();
            let f = if w.delta_y() > 0.0 { 1.15 } else { 1.0 / 1.15 };
            s.view.2 = (s.view.2 * f).clamp(0.05, 20.0);
        }
        draw(&g1);
    });
    let g2 = g.clone();
    dom::listen(canvas, "pointerdown", move |e| {
        let Some(p) = e.dyn_ref::<PointerEvent>() else {
            return;
        };
        let mut s = g2.borrow_mut();
        s.drag = Some((
            f64::from(p.client_x()),
            f64::from(p.client_y()),
            s.view.0,
            s.view.1,
        ));
    });
    let g3 = g.clone();
    dom::listen(canvas, "pointermove", move |e| {
        let Some(p) = e.dyn_ref::<PointerEvent>() else {
            return;
        };
        let mut s = g3.borrow_mut();
        if let Some((x, y, cx, cy)) = s.drag {
            let k = s.view.2;
            s.view.0 = cx - (f64::from(p.client_x()) - x) * k;
            s.view.1 = cy - (f64::from(p.client_y()) - y) * k;
            let (cx, cy, scale) = s.view;
            let (w, h) = (1000.0 * scale, 600.0 * scale);
            if let Some(t) = e
                .current_target()
                .and_then(|t| t.dyn_into::<Element>().ok())
            {
                let _ = t.set_attribute(
                    "viewBox",
                    &format!("{} {} {} {}", cx - w / 2.0, cy - h / 2.0, w, h),
                );
            }
        }
    });
    for ev in ["pointerup", "pointerleave"] {
        let g4 = g.clone();
        dom::listen(canvas, ev, move |_| g4.borrow_mut().drag = None);
    }
}
