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
        "[metadata]\nbooks_url = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"tv\"\n",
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
