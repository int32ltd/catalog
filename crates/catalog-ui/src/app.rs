//! The app shell: header, the main area, routing, and who is signed in.

use std::cell::{Cell, RefCell};

use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Element, Request, RequestCredentials, RequestInit, Response};

use crate::dom::{self, el, listen};
use crate::grpc_web::Status;
use crate::router::{DEFAULT_ORG, Route};
use crate::views;

/// Who is signed in, from `/auth/session`.
#[derive(Debug, Clone, Default)]
pub struct Session {
    /// Display name.
    pub name: String,
    /// The user's ref in the catalog.
    pub user: String,
}

thread_local! {
    static MAIN: RefCell<Option<Element>> = const { RefCell::new(None) };
    static SESSION: RefCell<Session> = RefCell::new(Session::default());
    /// Bumped on every navigation; a view that loaded data for an older one
    /// drops it.
    static GENERATION: Cell<u64> = const { Cell::new(0) };
}

fn window() -> web_sys::Window {
    web_sys::window().expect("a window")
}

/// Starts the app.
pub fn start() {
    wasm_bindgen_futures::spawn_local(async {
        match load_session().await {
            Ok(Some(s)) => {
                SESSION.with(|cell| *cell.borrow_mut() = s);
                shell();
                listen(&window(), "popstate", |_| render(current()));
                render(current());
            }
            Ok(None) => sign_in(),
            Err(e) => {
                let body = dom::document().body().expect("a body");
                dom::replace(
                    &body,
                    el("main")
                        .class("fatal")
                        .child(el("p").text(&format!("The catalog is unavailable: {e}"))),
                );
            }
        }
    });
}

/// Sends the browser to sign in, coming back to where it is now.
pub fn sign_in() {
    let loc = window().location();
    let here = format!(
        "{}{}",
        loc.pathname().unwrap_or_default(),
        loc.search().unwrap_or_default()
    );
    let _ = loc.set_href(&format!(
        "/auth/login?return={}",
        crate::router::encode(&here)
    ));
}

/// Handles an API error: signs in again when the session is gone;
/// otherwise returns a message to show.
pub fn failed(e: &Status) -> String {
    if e.code == Status::UNAUTHENTICATED {
        sign_in();
    }
    e.to_string()
}

async fn load_session() -> Result<Option<Session>, String> {
    let init = RequestInit::new();
    init.set_method("GET");
    init.set_credentials(RequestCredentials::SameOrigin);
    let req =
        Request::new_with_str_and_init("/auth/session", &init).map_err(|e| format!("{e:?}"))?;
    let resp: Response = JsFuture::from(window().fetch_with_request(&req))
        .await
        .map_err(|e| format!("{e:?}"))?
        .dyn_into()
        .map_err(|e| format!("{e:?}"))?;
    match resp.status() {
        200 => {}
        401 => return Ok(None),
        s => return Err(format!("HTTP {s}")),
    }
    let json = JsFuture::from(resp.json().map_err(|e| format!("{e:?}"))?)
        .await
        .map_err(|e| format!("{e:?}"))?;
    let get = |k: &str| {
        js_sys::Reflect::get(&json, &k.into())
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default()
    };
    Ok(Some(Session {
        name: get("name"),
        user: get("user"),
    }))
}

/// The signed-in user.
pub fn session() -> Session {
    SESSION.with(|s| s.borrow().clone())
}

/// The route the address bar shows.
pub fn current() -> Route {
    let loc = window().location();
    Route::parse(
        &loc.pathname().unwrap_or_default(),
        &loc.search().unwrap_or_default(),
    )
}

/// Goes to a route: a new history entry, then render.
pub fn go(route: Route) {
    let _ = window()
        .history()
        .and_then(|h| h.push_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&route.href())));
    render(route);
}

/// Replaces the current history entry's URL without rendering (for state
/// the view already shows, such as an expanded graph).
pub fn replace_url(route: &Route) {
    let _ = window().history().and_then(|h| {
        h.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&route.href()))
    });
}

/// A token for the current navigation; see [`still_current`].
pub fn generation() -> u64 {
    GENERATION.with(Cell::get)
}

/// Whether no navigation happened since `generation` was taken.
pub fn still_current(generation: u64) -> bool {
    GENERATION.with(Cell::get) == generation
}

/// The main area's element.
pub fn main_area() -> Element {
    MAIN.with(|m| m.borrow().clone())
        .expect("the shell is built")
}

fn render(route: Route) {
    GENERATION.with(|g| g.set(g.get() + 1));
    let main = main_area();
    let title = match &route {
        Route::Search { q, .. } if !q.is_empty() => format!("{q} — Catalog"),
        Route::Resource {
            kind, identifier, ..
        } => format!("{kind}:{identifier} — Catalog"),
        Route::Graph { .. } => "Graph — Catalog".into(),
        _ => "Catalog".into(),
    };
    dom::document().set_title(&title);
    match route {
        Route::Search { org, q, kind } => views::search::show(&main, org, q, kind),
        Route::Resource {
            org,
            kind,
            identifier,
        } => views::resource::show(&main, org, format!("{kind}:{identifier}")),
        Route::Graph { org, focus, depth } => views::graph::show(&main, org, focus, depth),
    }
    if let Some(input) = dom::document().get_element_by_id("header-q") {
        let _ = input.dyn_ref::<web_sys::HtmlInputElement>().map(|i| {
            if let Route::Search { q, .. } = current() {
                i.set_value(&q);
            }
        });
    }
}

fn shell() {
    let body = dom::document().body().expect("a body");
    let s = session();
    let header = el("header")
        .class("top")
        .child(
            crate::views::link(
                &Route::Search {
                    org: DEFAULT_ORG.into(),
                    q: String::new(),
                    kind: String::new(),
                },
                "Catalog",
            )
            .class("brand"),
        )
        .child(
            el("form")
                .class("top-search")
                .attr("role", "search")
                .on("submit", |e| {
                    e.prevent_default();
                    let q = dom::value("header-q");
                    let org = current().org().to_owned();
                    go(Route::Search {
                        org,
                        q,
                        kind: String::new(),
                    });
                })
                .child(
                    el("input")
                        .attr("id", "header-q")
                        .attr("type", "search")
                        .attr("placeholder", "Search the catalog")
                        .attr("aria-label", "Search the catalog")
                        .attr("autocomplete", "off"),
                ),
        )
        .child(
            el("div")
                .class("who")
                .child(crate::views::link(
                    &crate::router::resource(DEFAULT_ORG, &s.user),
                    &s.name,
                ))
                .child(
                    el("form")
                        .attr("method", "post")
                        .attr("action", "/auth/logout")
                        .child(
                            el("button")
                                .attr("type", "submit")
                                .class("link")
                                .text("Sign out"),
                        ),
                ),
        );
    let main = el("main").attr("id", "main").build();
    body.set_text_content(None);
    let _ = body.append_child(&header.build());
    let _ = body.append_child(&main);
    MAIN.with(|m| *m.borrow_mut() = Some(main));
}
