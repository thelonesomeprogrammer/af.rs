//! The optional review web UI: lists units afrs could not identify with confidence and lets a
//! human fix them, add items by hand and undo past operations. In normal operation nobody
//! needs to open it.
//!
//! An [axum] server on its own thread and tokio runtime; pages are rendered on the server with
//! Maud ([`pages`]). It shares the [`Engine`] with the daemon. The engine locks only its journal
//! and review queue, and only briefly, so pages are served while the daemon works. Handlers
//! run on the blocking pool, since the engine does file and network I/O. Every request is checked
//! for the optional basic-auth password, and every POST must come from a page of this same
//! host (`Origin`/`Referer`), which stops cross-site form posts.

mod api;
mod pages;
pub mod util;

use std::net::SocketAddr;
use std::sync::Arc;
use std::thread::JoinHandle;

use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, RawQuery, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use maud::Markup;
use tower_http::compression::CompressionLayer;
use tower_http::set_header::SetResponseHeaderLayer;

use crate::action::Outcome;
use crate::pipeline::{Engine, EventResult, Fix};
use util::{field, parse_form, url_encode};

const STYLE: &str = include_str!("style.css");
const SCRIPT: &str = include_str!("app.js");
/// Content hashes of the assets, computed at compile time. Pages link `/style.css?v=<hash>`,
/// so browsers can keep the files forever and still see a new build at once.
const STYLE_HASH: u64 = fnv1a(STYLE.as_bytes());
const SCRIPT_HASH: u64 = fnv1a(SCRIPT.as_bytes());
const MAX_BODY: usize = 1 << 20;
const CSP: &str = "default-src 'none'; style-src 'self'; script-src 'self'; connect-src 'self'; \
form-action 'self'; frame-ancestors 'none'";

type Shared = Arc<Engine>;
type Form = Vec<(String, String)>;

#[derive(Clone)]
struct AppState {
    engine: Shared,
    password: Option<Arc<str>>,
}

/// Start the web UI on `addr`. Returns the bound address (useful with port 0).
pub fn spawn(
    addr: &str,
    password: Option<String>,
    engine: Shared,
) -> Result<(SocketAddr, JoinHandle<()>)> {
    let listener =
        std::net::TcpListener::bind(addr).with_context(|| format!("cannot listen on {addr}"))?;
    listener.set_nonblocking(true)?;
    let bound = listener.local_addr()?;
    let app = router(AppState {
        engine,
        password: password.map(Arc::from),
    });
    let rt = tokio::runtime::Builder::new_multi_thread()
        // Handlers run on the blocking pool: one worker is plenty.
        .worker_threads(1)
        // Enough for a few slow requests (a preview with an online lookup) without blocking
        // the rest; tokio's default allows 512.
        .max_blocking_threads(16)
        .thread_name("web")
        .enable_all()
        .build()
        .context("cannot start the web runtime")?;
    let handle = std::thread::Builder::new()
        .name("web".into())
        .spawn(move || {
            let served = rt.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener)?;
                axum::serve(listener, app).await
            });
            if let Err(e) = served {
                tracing::error!("web UI stopped: {e}");
            }
        })?;
    Ok((bound, handle))
}

fn router(state: AppState) -> Router {
    let headers = [
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "same-origin"),
        (header::CONTENT_SECURITY_POLICY, CSP),
        (header::CACHE_CONTROL, "no-store"),
    ];
    let mut app = Router::new()
        .route("/", get(queue_page))
        .route("/api/items", get(api_items))
        .route("/api/entries", get(api_entries))
        .route("/api/history", get(api_history))
        .route(
            "/style.css",
            get(|headers: HeaderMap| asset(headers, STYLE, STYLE_HASH, "text/css; charset=utf-8")),
        )
        .route(
            "/app.js",
            get(|headers: HeaderMap| {
                asset(
                    headers,
                    SCRIPT,
                    SCRIPT_HASH,
                    "text/javascript; charset=utf-8",
                )
            }),
        )
        .route("/item/{id}", get(item_page))
        .route("/item/{id}/{action}", post(item_post))
        .route("/add", get(add_get).post(add_post))
        .route("/history", get(history_page))
        .route("/history/{batch}/undo", post(history_undo))
        .fallback(fallback)
        .method_not_allowed_fallback(fallback)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .layer(DefaultBodyLimit::max(MAX_BODY));
    for (name, value) in headers {
        // `if_not_present`: assets set their own long-lived Cache-Control.
        app = app.layer(SetResponseHeaderLayer::if_not_present(
            name,
            HeaderValue::from_static(value),
        ));
    }
    app.layer(CompressionLayer::new().gzip(true))
        .with_state(state)
}

/// Basic auth for everything; same-origin for every POST.
async fn guard(State(st): State<AppState>, req: Request, next: Next) -> Response {
    if let Some(pw) = &st.password
        && !util::basic_auth_ok(hdr(req.headers(), header::AUTHORIZATION), pw)
    {
        return (
            StatusCode::UNAUTHORIZED,
            [(
                header::WWW_AUTHENTICATE,
                "Basic realm=\"afrs\", charset=\"UTF-8\"",
            )],
            "authentication required",
        )
            .into_response();
    }
    if req.method() == Method::POST && !same_origin(req.headers()) {
        return text(StatusCode::FORBIDDEN, "cross-site request refused");
    }
    next.run(req).await
}

fn hdr(h: &HeaderMap, name: HeaderName) -> Option<&str> {
    h.get(name).and_then(|v| v.to_str().ok())
}

/// Is a POST coming from one of our own pages? Browsers always send `Origin` on form posts.
fn same_origin(h: &HeaderMap) -> bool {
    let Some(host) = hdr(h, header::HOST) else {
        return false;
    };
    let from = hdr(h, header::ORIGIN)
        .filter(|o| *o != "null")
        .or_else(|| hdr(h, header::REFERER));
    from.and_then(util::url_host)
        .is_some_and(|o| o.eq_ignore_ascii_case(host))
}

/// Run `f` with the engine on the blocking pool.
async fn with_engine<R: Send + 'static>(
    st: &AppState,
    f: impl FnOnce(&Engine) -> R + Send + 'static,
) -> R {
    let engine = st.engine.clone();
    tokio::task::spawn_blocking(move || f(&engine))
        .await
        .expect("web handler panicked")
}

fn html(status: StatusCode, body: Markup) -> Response {
    (status, body).into_response()
}

fn ok(body: Markup) -> Response {
    html(StatusCode::OK, body)
}

fn text(status: StatusCode, body: &'static str) -> Response {
    (status, body).into_response()
}

fn json<T: serde::Serialize>(v: &T) -> Response {
    match serde_json::to_string(v) {
        Ok(body) => ([(header::CONTENT_TYPE, "application/json")], body).into_response(),
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "serialization failed"),
    }
}

fn json_error(status: StatusCode, msg: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::json!({ "error": msg }).to_string(),
    )
        .into_response()
}

fn redirect(to: &str) -> Response {
    Redirect::to(to).into_response()
}

/// 64-bit FNV-1a, usable in `const` context.
const fn fnv1a(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut i = 0;
    while i < b.len() {
        h = (h ^ b[i] as u64).wrapping_mul(0x100000001b3);
        i += 1;
    }
    h
}

/// URL of an asset with its content hash, for `<link>`/`<script>`.
pub(crate) fn asset_url(name: &str) -> String {
    let hash = if name == "app.js" {
        SCRIPT_HASH
    } else {
        STYLE_HASH
    };
    format!("/{name}?v={hash:016x}")
}

/// A static asset: cacheable for a year (its URL changes with its content), with an ETag
/// so a plain reload is answered with `304 Not Modified`.
async fn asset(
    headers: HeaderMap,
    body: &'static str,
    hash: u64,
    content_type: &'static str,
) -> Response {
    let etag = format!("\"{hash:016x}\"");
    let cache = [
        (header::ETAG, etag.clone()),
        (
            header::CACHE_CONTROL,
            "public, max-age=31536000, immutable".to_string(),
        ),
    ];
    let fresh = hdr(&headers, header::IF_NONE_MATCH)
        .is_some_and(|v| v.split(',').any(|t| t.trim() == etag || t.trim() == "*"));
    if fresh {
        return (StatusCode::NOT_MODIFIED, cache).into_response();
    }
    (cache, [(header::CONTENT_TYPE, content_type)], body).into_response()
}

async fn fallback(method: Method) -> Response {
    match method {
        Method::GET | Method::HEAD | Method::POST => {
            html(StatusCode::NOT_FOUND, pages::not_found())
        }
        _ => text(StatusCode::METHOD_NOT_ALLOWED, "method not allowed"),
    }
}

fn query(q: Option<String>) -> Form {
    parse_form(q.as_deref().unwrap_or_default())
}

async fn queue_page(State(st): State<AppState>, RawQuery(q): RawQuery) -> Response {
    let q = query(q);
    with_engine(&st, move |e| {
        let list = api::item_list(e.review().items(), field(&q, "page"), field(&q, "q"));
        ok(pages::queue(&list, field(&q, "msg")))
    })
    .await
}

async fn api_items(State(st): State<AppState>, RawQuery(q): RawQuery) -> Response {
    let q = query(q);
    with_engine(&st, move |e| {
        json(&api::item_list(
            e.review().items(),
            field(&q, "page"),
            field(&q, "q"),
        ))
    })
    .await
}

async fn api_entries(State(st): State<AppState>, RawQuery(q): RawQuery) -> Response {
    let q = query(q);
    with_engine(&st, move |e| match api::resolve_dir(e, field(&q, "dir")) {
        Some((dir, input)) => json(&api::entry_list(
            e,
            &dir,
            &input,
            field(&q, "page"),
            field(&q, "q"),
            flag(&q, "unplaced"),
        )),
        None => json_error(StatusCode::NOT_FOUND, "not a folder inside a watch input"),
    })
    .await
}

async fn api_history(State(st): State<AppState>, RawQuery(q): RawQuery) -> Response {
    let q = query(q);
    with_engine(&st, move |e| {
        json(&api::history_list(
            e.journal().entries(),
            field(&q, "page"),
            field(&q, "q"),
        ))
    })
    .await
}

async fn item_page(State(st): State<AppState>, UrlPath(id): UrlPath<String>) -> Response {
    let Ok(id) = id.parse::<u64>() else {
        return html(StatusCode::NOT_FOUND, pages::not_found());
    };
    with_engine(&st, move |e| match e.review().get(id).cloned() {
        Some(it) => {
            let fix = pages::initial_fix(&it);
            let before = e.previous_placements(&it);
            ok(pages::item(
                &it,
                e.item_output(&it),
                &before,
                &fix,
                None,
                None,
            ))
        }
        None => html(StatusCode::NOT_FOUND, pages::not_found()),
    })
    .await
}

async fn add_get(State(st): State<AppState>, RawQuery(q): RawQuery) -> Response {
    let q = query(q);
    with_engine(&st, move |e| add_page(e, &q, None)).await
}

async fn add_post(State(st): State<AppState>, body: String) -> Response {
    let form = parse_form(&body);
    with_engine(&st, move |e| {
        let path = field(&form, "path").map(str::trim).unwrap_or_default();
        let kind = field(&form, "kind").and_then(|k| k.parse().ok());
        if path.is_empty() {
            return add_page(e, &[], Some("Enter the path of a file or folder."));
        }
        match e.add_manual(std::path::Path::new(path), kind) {
            Ok(id) => redirect(&format!("/item/{id}")),
            Err(err) => {
                let parent = std::path::Path::new(path)
                    .parent()
                    .map(|p| vec![("dir".to_string(), p.display().to_string())])
                    .unwrap_or_default();
                add_page(e, &parent, Some(&format!("{err:#}")))
            }
        }
    })
    .await
}

/// `GET /add`: the watch folders, or one page of a folder inside a watch input (`dir`),
/// filtered by `q` and `unplaced`. Paths outside the watch inputs are never listed.
fn add_page(e: &Engine, q: &[(String, String)], error: Option<&str>) -> Response {
    let watches: Vec<_> = e
        .watch_folders()
        .map(|(i, o, k)| (i.to_path_buf(), o.to_path_buf(), k))
        .collect();
    let list = api::resolve_dir(e, field(q, "dir")).map(|(d, input)| {
        api::entry_list(
            e,
            &d,
            &input,
            field(q, "page"),
            field(q, "q"),
            flag(q, "unplaced"),
        )
    });
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    html(status, pages::add(&watches, list.as_ref(), error))
}

async fn history_page(State(st): State<AppState>, RawQuery(q): RawQuery) -> Response {
    let q = query(q);
    with_engine(&st, move |e| {
        let list = api::history_list(e.journal().entries(), field(&q, "page"), field(&q, "q"));
        ok(pages::history(&list, field(&q, "msg"), None))
    })
    .await
}

async fn history_undo(
    State(st): State<AppState>,
    UrlPath(batch): UrlPath<String>,
    body: String,
) -> Response {
    let Ok(batch) = batch.parse::<u64>() else {
        return html(StatusCode::NOT_FOUND, pages::not_found());
    };
    let form = parse_form(&body);
    with_engine(&st, move |e| {
        let page = page_param(&form);
        match e.undo_batch(batch) {
            Ok(undone) if undone.is_empty() => redirect(&format!(
                "/history?{page}msg={}",
                url_encode("Nothing to undo")
            )),
            Ok(undone) => redirect(&format!(
                "/history?{page}msg={}",
                url_encode(&format!(
                    "Undid {} operation{}",
                    undone.len(),
                    if undone.len() == 1 { "" } else { "s" }
                ))
            )),
            Err(err) => {
                let list = api::history_list(
                    e.journal().entries(),
                    field(&form, "page"),
                    field(&form, "q"),
                );
                html(
                    StatusCode::CONFLICT,
                    pages::history(&list, None, Some(&format!("{err:#}"))),
                )
            }
        }
    })
    .await
}

async fn item_post(
    State(st): State<AppState>,
    UrlPath((id, action)): UrlPath<(String, String)>,
    body: String,
) -> Response {
    let Ok(id) = id.parse::<u64>() else {
        return html(StatusCode::NOT_FOUND, pages::not_found());
    };
    let form = parse_form(&body);
    with_engine(&st, move |e| item_action(e, id, &action, &form)).await
}

fn fix_from(form: &[(String, String)], default_kind: crate::config::Kind) -> Fix {
    let keys = form
        .iter()
        .filter(|(k, _)| k == "k")
        .map(|(_, v)| v.clone());
    let vals = form
        .iter()
        .filter(|(k, _)| k == "v")
        .map(|(_, v)| v.clone());
    let opt = |k: &str| {
        field(form, k)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(String::from)
    };
    Fix {
        kind: field(form, "kind")
            .and_then(|k| k.parse().ok())
            .unwrap_or(default_kind),
        vars: keys
            .zip(vals)
            .filter(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty())
            .collect(),
        format: opt("format"),
        dest: opt("dest"),
        lookup: field(form, "lookup").is_some(),
    }
}

/// `page=N&q=...&` for the list page a form came from (empty for the unfiltered first page).
fn page_param(form: &[(String, String)]) -> String {
    let page = field(form, "page")
        .and_then(|p| p.trim().parse::<usize>().ok())
        .filter(|&p| p > 1)
        .map(|p| format!("page={p}&"))
        .unwrap_or_default();
    let q = field(form, "q")
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(|q| format!("q={}&", url_encode(q)))
        .unwrap_or_default();
    page + &q
}

/// Is a checkbox-style query flag set (`1`, `on`, ...; not `0` or empty)?
fn flag(q: &[(String, String)], key: &str) -> bool {
    field(q, key).is_some_and(|v| !v.is_empty() && v != "0")
}

/// Back to the list, on the page the form came from (if any).
fn back(form: &[(String, String)], msg: &str) -> Response {
    redirect(&format!("/?{}msg={}", page_param(form), url_encode(msg)))
}

fn item_action(e: &Engine, id: u64, action: &str, form: &[(String, String)]) -> Response {
    let Some(item) = e.review().get(id).cloned() else {
        return html(StatusCode::NOT_FOUND, pages::not_found());
    };
    let fix = fix_from(form, item.kind);
    let name = item
        .unit
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let output = e.item_output(&item).map(|p| p.to_path_buf());
    let before = e.previous_placements(&item);
    let form_page = |status: StatusCode, fix: &Fix, msg: &str| {
        html(
            status,
            pages::item(&item, output.as_deref(), &before, fix, None, Some(msg)),
        )
    };
    match action {
        "preview" => match e.preview(id, &fix) {
            Ok(plan) => {
                // Show what the lookup filled in, so Apply submits exactly what was seen.
                let shown = Fix {
                    vars: plan.vars.clone().into_iter().collect(),
                    ..fix
                };
                ok(pages::item(
                    &item,
                    output.as_deref(),
                    &before,
                    &shown,
                    Some(&plan),
                    None,
                ))
            }
            Err(err) => form_page(StatusCode::UNPROCESSABLE_ENTITY, &fix, &format!("{err:#}")),
        },
        "apply" => match e.apply(id, &fix) {
            Ok(events) => {
                if e.review().get(id).is_none() {
                    let dst = events
                        .first()
                        .and_then(|ev| match &ev.result {
                            EventResult::Outcome(Outcome::Done { dst, .. }) => Some(dst.clone()),
                            _ => None,
                        })
                        .map(|d| {
                            let out = output.as_deref().unwrap_or(std::path::Path::new(""));
                            format!(" → {}", d.strip_prefix(out).unwrap_or(&d).display())
                        })
                        .unwrap_or_default();
                    return back(form, &format!("Placed {name}{dst}"));
                }
                let why: Vec<String> = events
                    .iter()
                    .filter_map(|ev| match &ev.result {
                        EventResult::Outcome(Outcome::Skipped { dst, reason }) => {
                            Some(format!("{}: {reason}", dst.display()))
                        }
                        EventResult::Outcome(Outcome::Planned { dst, .. }) => {
                            Some(format!("dry run only (action = test): {}", dst.display()))
                        }
                        EventResult::Error(err) => Some(err.clone()),
                        _ => None,
                    })
                    .collect();
                form_page(
                    StatusCode::CONFLICT,
                    &fix,
                    &format!("Not placed: {}", why.join("; ")),
                )
            }
            Err(err) => form_page(StatusCode::UNPROCESSABLE_ENTITY, &fix, &format!("{err:#}")),
        },
        "retry" => match e.retry(id) {
            Ok(report) if report.held() > 0 => {
                back(form, &format!("{name} is still not identified"))
            }
            Ok(report) if report.errors() > 0 => back(form, &format!("{name}: retry failed")),
            Ok(report) if report.done() > 0 => back(form, &format!("Placed {name}")),
            Ok(_) => back(form, &format!("Retried {name}")),
            Err(err) => back(form, &format!("{name}: {err:#}")),
        },
        "dismiss" => match e.dismiss(id) {
            Ok(()) if item.reason == crate::review::HoldReason::Manual => {
                back(form, &format!("Cancelled {name}"))
            }
            Ok(()) => back(form, &format!("Dismissed {name}")),
            Err(err) => back(form, &format!("{name}: {err:#}")),
        },
        _ => html(StatusCode::NOT_FOUND, pages::not_found()),
    }
}
