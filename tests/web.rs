//! The review web UI over real HTTP: listing, preview, apply, auth and CSRF protection.

mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use afrs::config::Config;
use afrs::pipeline::Engine;
use common::*;

fn start(s: &Sandbox, password: Option<&str>) -> (SocketAddr, Arc<Mutex<Engine>>) {
    s.write_config(
        "uncertain = \"hold\"",
        "[metadata]\nbooks_url = \"\"\naudible_region = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"tv\"\n",
    );
    let cfg = Config::load(Some(&s.config_path()), |_| None).unwrap();
    let mut engine = Engine::new(cfg, None).unwrap();
    engine.run_all();
    let engine = Arc::new(Mutex::new(engine));
    let (addr, _) =
        afrs::web::spawn("127.0.0.1:0", password.map(String::from), engine.clone()).unwrap();
    (addr, engine)
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .build()
        .into()
}

fn get(addr: SocketAddr, path: &str, auth: Option<&str>) -> (u16, String) {
    let mut req = agent().get(format!("http://{addr}{path}"));
    if let Some(a) = auth {
        req = req.header("Authorization", a);
    }
    let mut r = req.call().unwrap();
    (r.status().as_u16(), r.body_mut().read_to_string().unwrap())
}

fn post(addr: SocketAddr, path: &str, origin: Option<&str>, body: &str) -> (u16, String, String) {
    let mut req = agent()
        .post(format!("http://{addr}{path}"))
        .content_type("application/x-www-form-urlencoded");
    if let Some(o) = origin {
        req = req.header("Origin", o);
    }
    let mut r = req.send(body).unwrap();
    let loc = r
        .headers()
        .get("location")
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    (
        r.status().as_u16(),
        r.body_mut().read_to_string().unwrap(),
        loc,
    )
}

#[test]
fn list_preview_apply() {
    let s = Sandbox::new();
    s.file("<script>alert(1)</script>.mkv", b"1");
    let (addr, engine) = start(&s, None);
    let origin = format!("http://{addr}");

    let (st, html) = get(addr, "/", None);
    assert_eq!(st, 200);
    assert!(html.contains("1 item needs attention"), "{html}");
    assert!(html.contains("&lt;script&gt;"), "escaped");
    assert!(!html.contains("<script>"), "not injected");
    let id = engine.lock().unwrap().review.items()[0].id;

    let (st, html) = get(addr, &format!("/item/{id}"), None);
    assert_eq!(st, 200);
    assert!(html.contains("not identified"), "{html}");

    let form = "kind=tv&k=show&v=Fixed+Show&k=season&v=2&k=episode&v=5&k=&v=";
    let (st, html, _) = post(addr, &format!("/item/{id}/preview"), Some(&origin), form);
    assert_eq!(st, 200, "{html}");
    assert!(
        html.contains("Fixed Show/Season 02/Fixed Show - S02E05.mkv"),
        "{html}"
    );
    assert!(s.library().is_empty());

    let (st, _, loc) = post(addr, &format!("/item/{id}/apply"), Some(&origin), form);
    assert_eq!(st, 303);
    assert!(loc.starts_with("/?msg=Placed"), "{loc}");
    assert_eq!(
        s.library(),
        ["Fixed Show/Season 02/Fixed Show - S02E05.mkv"]
    );

    let (_, html) = get(addr, "/", None);
    assert!(html.contains("Nothing needs attention"), "{html}");
    let (st, _) = get(addr, &format!("/item/{id}"), None);
    assert_eq!(st, 404);

    // The placement shows up in the history, and can be undone from there.
    let (st, html) = get(addr, "/history", None);
    assert_eq!(st, 200);
    assert!(html.contains("Fixed Show - S02E05.mkv"), "{html}");
    let batch = engine.lock().unwrap().journal.entries()[0].batch;
    let (st, _, _) = post(addr, &format!("/history/{batch}/undo"), None, "");
    assert_eq!(st, 403, "undo is a POST like the others: same-origin only");
    let (st, _, loc) = post(addr, &format!("/history/{batch}/undo"), Some(&origin), "");
    assert_eq!(st, 303);
    assert!(loc.starts_with("/history?msg=Undid"), "{loc}");
    assert!(s.library().is_empty(), "{:?}", s.library());
    let (_, html) = get(addr, "/history", None);
    assert!(html.contains("Nothing placed yet"), "{html}");
}

#[test]
fn bad_fix_shows_the_error() {
    let s = Sandbox::new();
    s.file("x.mkv", b"1");
    let (addr, engine) = start(&s, None);
    let id = engine.lock().unwrap().review.items()[0].id;
    let (st, html, _) = post(
        addr,
        &format!("/item/{id}/apply"),
        Some(&format!("http://{addr}")),
        "kind=tv&k=show&v=Only+A+Show",
    );
    assert_eq!(st, 422);
    assert!(
        html.contains("season"),
        "names the missing variable: {html}"
    );
    assert_eq!(engine.lock().unwrap().review.items().len(), 1);
}

#[test]
fn cross_site_posts_are_refused() {
    let s = Sandbox::new();
    s.file("x.mkv", b"1");
    let (addr, engine) = start(&s, None);
    let id = engine.lock().unwrap().review.items()[0].id;
    for origin in [Some("http://evil.example"), None] {
        let (st, _, _) = post(addr, &format!("/item/{id}/dismiss"), origin, "");
        assert_eq!(st, 403, "{origin:?}");
    }
    assert_eq!(engine.lock().unwrap().review.items().len(), 1);

    let (st, _, loc) = post(
        addr,
        &format!("/item/{id}/dismiss"),
        Some(&format!("http://{addr}")),
        "",
    );
    assert_eq!((st, loc.starts_with("/?msg=Dismissed")), (303, true));
    assert!(engine.lock().unwrap().review.items().is_empty());
}

#[test]
fn password_is_required_when_set() {
    let s = Sandbox::new();
    let (addr, _) = start(&s, Some("hunter2"));
    assert_eq!(get(addr, "/", None).0, 401);
    // "any:wrong"
    assert_eq!(get(addr, "/", Some("Basic YW55Ondyb25n")).0, 401);
    // "any:hunter2"
    let (st, html) = get(addr, "/", Some("Basic YW55Omh1bnRlcjI="));
    assert_eq!(st, 200);
    assert!(html.contains("Nothing needs attention"));
    assert_eq!(
        get(addr, "/style.css", Some("Basic YW55Omh1bnRlcjI=")).0,
        200
    );
}

#[test]
fn add_an_item_by_hand() {
    let s = Sandbox::new();
    s.file("S01E01 placed.mkv", b"0");
    let (addr, engine) = start(&s, None);
    // Something that was never held: a folder of home videos.
    s.file("home/video.mkv", b"1");
    let origin = format!("http://{addr}");

    let (st, html) = get(addr, "/add", None);
    assert_eq!(st, 200);
    assert!(html.contains(&s.input().display().to_string()), "{html}");

    let dir = afrs::web::util::url_encode(&s.input().display().to_string());
    let (st, html) = get(addr, &format!("/add?dir={dir}"), None);
    assert_eq!(st, 200);
    assert!(html.contains("home/"), "{html}");
    assert!(html.contains("waiting for review"), "{html}");

    // Nothing outside the watch inputs is listed.
    let (_, html) = get(addr, "/add?dir=/etc", None);
    assert!(!html.contains("passwd"), "{html}");
    let (_, html) = get(addr, &format!("/add?dir={dir}%2F..%2F.."), None);
    assert!(!html.contains("Import"), "{html}");

    let p = afrs::web::util::url_encode(&s.input().join("home/video.mkv").display().to_string());
    let (st, _, loc) = post(addr, "/add", Some(&origin), &format!("path={p}"));
    assert_eq!(st, 303);
    assert!(loc.starts_with("/item/"), "{loc}");
    let (_, html) = get(addr, &loc, None);
    assert!(html.contains("added by hand"), "{html}");
    assert!(html.contains("Cancel"), "{html}");

    let form = "kind=movie&k=title&v=Family+Trip&k=year&v=2004";
    let (st, _, back) = post(addr, &format!("{loc}/apply"), Some(&origin), form);
    assert_eq!(st, 303, "{back}");
    assert!(
        s.library()
            .contains(&"Family Trip (2004)/Family Trip (2004).mkv".to_string()),
        "{:?}",
        s.library()
    );

    // Outside paths and cross-site posts are refused.
    let (st, html, _) = post(addr, "/add", Some(&origin), "path=%2Fetc%2Fpasswd");
    assert_eq!(st, 422);
    assert!(
        html.contains("not inside any configured watch input"),
        "{html}"
    );
    let (st, _, _) = post(
        addr,
        "/add",
        Some("http://evil.example"),
        &format!("path={p}"),
    );
    assert_eq!(st, 403);
    drop(engine);
}

fn get_with_headers(addr: SocketAddr, path: &str) -> (u16, String, String, String) {
    let mut r = agent().get(format!("http://{addr}{path}")).call().unwrap();
    let hdr = |n: &str| {
        r.headers()
            .get(n)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default()
    };
    let (ct, csp) = (hdr("content-type"), hdr("content-security-policy"));
    (
        r.status().as_u16(),
        ct,
        csp,
        r.body_mut().read_to_string().unwrap(),
    )
}

fn cards(html: &str) -> usize {
    html.matches("<article class=\"card\">").count()
}

#[test]
fn queue_is_paged_ten_at_a_time() {
    let s = Sandbox::new();
    for i in 0..11 {
        s.file(&format!("unknown{i:02}.mkv"), b"1");
    }
    s.file("<script>alert(1)</script>.mkv", b"1");
    let (addr, engine) = start(&s, None);
    let origin = format!("http://{addr}");
    assert_eq!(engine.lock().unwrap().review.items().len(), 12);

    let (st, html) = get(addr, "/", None);
    assert_eq!(st, 200);
    assert!(html.contains("12 items need attention"), "{html}");
    assert_eq!(cards(&html), 10);
    assert!(html.contains("href=\"/?page=2\""), "pager: {html}");
    assert!(html.contains("1–10 of 12"), "{html}");

    let (_, html) = get(addr, "/?page=2", None);
    assert_eq!(cards(&html), 2);
    assert!(html.contains("11–12 of 12"), "{html}");
    let (_, html) = get(addr, "/?page=99", None);
    assert_eq!(cards(&html), 2, "clamped to the last page");

    let (st, ct, _, body) = get_with_headers(addr, "/api/items?page=2");
    assert_eq!(st, 200);
    assert!(ct.starts_with("application/json"), "{ct}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["page"], 2);
    assert_eq!(v["pages"], 2);
    assert_eq!(v["total"], 12);
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items[0]["id"].is_u64());
    assert!(items[0]["files"].is_array());
    // Raw data in JSON; the page script inserts it as text, never as HTML.
    assert!(
        items
            .iter()
            .any(|it| it["src"] == "<script>alert(1)</script>.mkv"),
        "{body}"
    );

    // Dismissing from page 2 comes back to page 2.
    let id = items[0]["id"].as_u64().unwrap();
    let (st, _, loc) = post(
        addr,
        &format!("/item/{id}/dismiss"),
        Some(&origin),
        "page=2",
    );
    assert_eq!(st, 303);
    assert!(loc.starts_with("/?page=2&msg=Dismissed"), "{loc}");
    let (_, html) = get(addr, &loc, None);
    assert!(html.contains("11 items need attention"), "{html}");
    assert_eq!(cards(&html), 1);
}

#[test]
fn folder_browser_is_paged() {
    let s = Sandbox::new();
    let (addr, _engine) = start(&s, None);
    for i in 0..12 {
        s.file(&format!("lots/file{i:02}.mkv"), b"1");
    }
    s.file("lots/sub/inner.mkv", b"1");
    let dir = s.input().join("lots").display().to_string();
    let q = afrs::web::util::url_encode(&dir);

    let (st, html) = get(addr, &format!("/add?dir={q}"), None);
    assert_eq!(st, 200);
    assert_eq!(html.matches("<li class=\"row").count(), 10);
    assert!(html.contains("sub/"), "folders first: {html}");
    assert!(html.contains(&format!("/add?dir={q}&amp;page=2")), "{html}");

    let (_, html) = get(addr, &format!("/add?dir={q}&page=2"), None);
    assert_eq!(html.matches("<li class=\"row").count(), 3);
    assert!(html.contains("file11.mkv"), "{html}");

    let (st, _, _, body) = get_with_headers(addr, &format!("/api/entries?dir={q}&page=2"));
    assert_eq!(st, 200);
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (v["total"].as_u64(), v["pages"].as_u64()),
        (Some(13), Some(2))
    );
    assert_eq!(v["entries"].as_array().unwrap().len(), 3);
    assert_eq!(v["dir"], dir);

    let (st, _, _, body) = get_with_headers(addr, "/api/entries?dir=%2Fetc");
    assert_eq!(st, 404);
    assert!(!body.contains("passwd"), "{body}");
}

#[test]
fn script_is_served_and_allowed() {
    let s = Sandbox::new();
    let (addr, _) = start(&s, None);
    let (st, ct, _, body) = get_with_headers(addr, "/app.js");
    assert_eq!(st, 200);
    assert!(ct.starts_with("text/javascript"), "{ct}");
    assert!(body.contains("/api/items"));
    assert!(!body.contains("innerHTML"), "data is never parsed as HTML");
    let (_, _, csp, html) = get_with_headers(addr, "/");
    assert!(csp.contains("script-src 'self'"), "{csp}");
    assert!(csp.contains("default-src 'none'"), "{csp}");
    // Assets are linked by content hash, so they can be cached for good.
    let src = html
        .split("<script src=\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .unwrap();
    assert!(src.starts_with("/app.js?v="), "{html}");
}

/// A raw HTTP/1.1 GET, to see exactly what goes over the wire.
fn raw_get(addr: SocketAddr, path: &str, extra: &str) -> (String, Vec<u8>) {
    use std::io::{Read, Write};
    let mut c = std::net::TcpStream::connect(addr).unwrap();
    write!(
        c,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n{extra}\r\n"
    )
    .unwrap();
    let mut buf = Vec::new();
    c.read_to_end(&mut buf).unwrap();
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
    (head, buf[end + 4..].to_vec())
}

#[test]
fn assets_are_cached_and_responses_compressed() {
    let s = Sandbox::new();
    let (addr, _) = start(&s, None);
    let (head, _) = raw_get(addr, "/style.css?v=x", "");
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(
        head.contains("cache-control: public, max-age=31536000, immutable"),
        "{head}"
    );
    assert!(head.contains("x-content-type-options: nosniff"), "{head}");
    let etag = head
        .lines()
        .find_map(|l| l.strip_prefix("etag: "))
        .unwrap()
        .to_string();
    let (head, body) = raw_get(addr, "/style.css", &format!("If-None-Match: {etag}\r\n"));
    assert!(head.starts_with("http/1.1 304"), "{head}");
    assert!(body.is_empty());

    // Pages stay uncached; they and the assets are gzipped when the browser accepts it.
    let (head, body) = raw_get(addr, "/", "Accept-Encoding: gzip\r\n");
    assert!(head.contains("cache-control: no-store"), "{head}");
    assert!(head.contains("content-encoding: gzip"), "{head}");
    // Chunked: skip the first chunk-size line.
    let start = body.windows(2).position(|w| w == b"\r\n").unwrap() + 2;
    assert_eq!(&body[start..start + 2], [0x1f, 0x8b], "gzip magic");
    let (head, _) = raw_get(addr, "/app.js", "Accept-Encoding: gzip\r\n");
    assert!(head.contains("content-encoding: gzip"), "{head}");
    let (head, _) = raw_get(addr, "/", "");
    assert!(!head.contains("content-encoding"), "{head}");
}
