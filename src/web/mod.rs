//! The optional review web UI: lists units afrs could not identify with confidence and lets a
//! human fix them. In normal operation nobody needs to open it.
//!
//! A tiny synchronous HTTP server on its own thread. It shares the [`Engine`] with the daemon
//! through a mutex. Every request is checked for the optional basic-auth password, and every
//! POST must come from a page of this same host (`Origin`/`Referer`), which stops cross-site
//! form posts.

mod pages;
pub mod util;

use std::io::Read;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use anyhow::{Result, anyhow};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::action::Outcome;
use crate::pipeline::{Engine, EventResult, Fix};
use util::{field, parse_form, url_encode};

const STYLE: &str = include_str!("style.css");
const MAX_BODY: u64 = 1 << 20;

type Shared = Arc<Mutex<Engine>>;

/// Start the web UI on `addr`. Returns the bound address (useful with port 0).
pub fn spawn(
    addr: &str,
    password: Option<String>,
    engine: Shared,
) -> Result<(SocketAddr, JoinHandle<()>)> {
    let server = Server::http(addr).map_err(|e| anyhow!("cannot listen on {addr}: {e}"))?;
    let bound = server
        .server_addr()
        .to_ip()
        .ok_or_else(|| anyhow!("not an IP address: {addr}"))?;
    let handle = std::thread::Builder::new()
        .name("web".into())
        .spawn(move || {
            for req in server.incoming_requests() {
                handle(req, password.as_deref(), &engine);
            }
        })?;
    Ok((bound, handle))
}

struct Reply {
    status: u16,
    body: String,
    content_type: &'static str,
    location: Option<String>,
}

impl Reply {
    fn html(status: u16, body: String) -> Self {
        Self {
            status,
            body,
            content_type: "text/html; charset=utf-8",
            location: None,
        }
    }
    fn text(status: u16, body: &str) -> Self {
        Self {
            status,
            body: body.into(),
            content_type: "text/plain; charset=utf-8",
            location: None,
        }
    }
    fn redirect(to: String) -> Self {
        Self {
            status: 303,
            body: String::new(),
            content_type: "text/plain; charset=utf-8",
            location: Some(to),
        }
    }
}

fn header<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str())
}

fn h(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("valid header")
}

fn handle(mut req: Request, password: Option<&str>, engine: &Shared) {
    let reply = if let Some(pw) = password
        && !util::basic_auth_ok(header(&req, "authorization"), pw)
    {
        let r = Response::from_string("authentication required")
            .with_status_code(401)
            .with_header(h(
                "WWW-Authenticate",
                "Basic realm=\"afrs\", charset=\"UTF-8\"",
            ));
        let _ = req.respond(r);
        return;
    } else {
        route(&mut req, engine)
    };
    let mut r = Response::from_string(reply.body)
        .with_status_code(reply.status)
        .with_header(h("Content-Type", reply.content_type))
        .with_header(h("X-Frame-Options", "DENY"))
        .with_header(h("X-Content-Type-Options", "nosniff"))
        .with_header(h("Referrer-Policy", "same-origin"))
        .with_header(h(
            "Content-Security-Policy",
            "default-src 'none'; style-src 'self'; form-action 'self'; frame-ancestors 'none'",
        ))
        .with_header(h("Cache-Control", "no-store"));
    if let Some(loc) = reply.location {
        r = r.with_header(h("Location", &loc));
    }
    let _ = req.respond(r);
}

/// Is a POST coming from one of our own pages? Browsers always send `Origin` on form posts.
fn same_origin(req: &Request) -> bool {
    let Some(host) = header(req, "host") else {
        return false;
    };
    let from = header(req, "origin")
        .filter(|o| *o != "null")
        .or_else(|| header(req, "referer"));
    from.and_then(util::url_host)
        .is_some_and(|o| o.eq_ignore_ascii_case(host))
}

fn lock(engine: &Shared) -> MutexGuard<'_, Engine> {
    engine.lock().unwrap_or_else(|e| e.into_inner())
}

fn route(req: &mut Request, engine: &Shared) -> Reply {
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let method = req.method().clone();

    match (&method, segs.as_slice()) {
        (Method::Get | Method::Head, []) => {
            let q = parse_form(query);
            let e = lock(engine);
            Reply::html(200, pages::queue(e.review.items(), field(&q, "msg")))
        }
        (Method::Get | Method::Head, ["style.css"]) => Reply {
            status: 200,
            body: STYLE.into(),
            content_type: "text/css; charset=utf-8",
            location: None,
        },
        (Method::Get | Method::Head, ["item", id]) => {
            let Ok(id) = id.parse() else {
                return Reply::html(404, pages::not_found());
            };
            let e = lock(engine);
            match e.review.get(id) {
                Some(it) => {
                    let fix = pages::initial_fix(it);
                    Reply::html(200, pages::item(it, e.item_output(it), &fix, None, None))
                }
                None => Reply::html(404, pages::not_found()),
            }
        }
        (Method::Post, ["item", id, action]) => {
            if !same_origin(req) {
                return Reply::text(403, "cross-site request refused");
            }
            let Ok(id) = id.parse::<u64>() else {
                return Reply::html(404, pages::not_found());
            };
            let mut body = String::new();
            if req
                .as_reader()
                .take(MAX_BODY)
                .read_to_string(&mut body)
                .is_err()
            {
                return Reply::text(400, "unreadable request body");
            }
            let form = parse_form(&body);
            post(engine, id, action, &form)
        }
        (Method::Get | Method::Head, _) | (Method::Post, _) => Reply::html(404, pages::not_found()),
        _ => Reply::text(405, "method not allowed"),
    }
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

fn back(msg: &str) -> Reply {
    Reply::redirect(format!("/?msg={}", url_encode(msg)))
}

fn post(engine: &Shared, id: u64, action: &str, form: &[(String, String)]) -> Reply {
    let mut e = lock(engine);
    let Some(item) = e.review.get(id).cloned() else {
        return Reply::html(404, pages::not_found());
    };
    let fix = fix_from(form, item.kind);
    let name = item
        .unit
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match action {
        "preview" => {
            let output = e.item_output(&item).map(|p| p.to_path_buf());
            match e.preview(id, &fix) {
                Ok(plan) => {
                    // Show what the lookup filled in, so Apply submits exactly what was seen.
                    let shown = Fix {
                        vars: plan.vars.clone().into_iter().collect(),
                        ..fix
                    };
                    Reply::html(
                        200,
                        pages::item(&item, output.as_deref(), &shown, Some(&plan), None),
                    )
                }
                Err(err) => Reply::html(
                    422,
                    pages::item(
                        &item,
                        output.as_deref(),
                        &fix,
                        None,
                        Some(&format!("{err:#}")),
                    ),
                ),
            }
        }
        "apply" => match e.apply(id, &fix) {
            Ok(events) => {
                if e.review.get(id).is_none() {
                    let dst = events
                        .first()
                        .and_then(|ev| match &ev.result {
                            EventResult::Outcome(Outcome::Done { dst, .. }) => Some(dst.clone()),
                            _ => None,
                        })
                        .map(|d| {
                            let out = e.item_output(&item).unwrap_or(std::path::Path::new(""));
                            format!(" → {}", d.strip_prefix(out).unwrap_or(&d).display())
                        })
                        .unwrap_or_default();
                    return back(&format!("Placed {name}{dst}"));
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
                let output = e.item_output(&item).map(|p| p.to_path_buf());
                let msg = format!("Not placed: {}", why.join("; "));
                Reply::html(
                    409,
                    pages::item(&item, output.as_deref(), &fix, None, Some(&msg)),
                )
            }
            Err(err) => {
                let output = e.item_output(&item).map(|p| p.to_path_buf());
                Reply::html(
                    422,
                    pages::item(
                        &item,
                        output.as_deref(),
                        &fix,
                        None,
                        Some(&format!("{err:#}")),
                    ),
                )
            }
        },
        "retry" => match e.retry(id) {
            Ok(report) if report.held() > 0 => back(&format!("{name} is still not identified")),
            Ok(report) if report.errors() > 0 => back(&format!("{name}: retry failed")),
            Ok(report) if report.done() > 0 => back(&format!("Placed {name}")),
            Ok(_) => back(&format!("Retried {name}")),
            Err(err) => back(&format!("{name}: {err:#}")),
        },
        "dismiss" => match e.dismiss(id) {
            Ok(()) => back(&format!("Dismissed {name}")),
            Err(err) => back(&format!("{name}: {err:#}")),
        },
        _ => Reply::html(404, pages::not_found()),
    }
}
