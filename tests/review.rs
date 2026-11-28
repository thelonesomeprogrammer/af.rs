//! Review queue: uncertain units are held instead of guessed, and fixed through the engine API
//! the web UI uses.

mod common;

use std::path::Path;

use afrs::config::{Config, Kind};
use afrs::pipeline::{Engine, EventResult, Fix};
use afrs::review::HoldReason;
use common::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn engine(s: &Sandbox) -> Engine {
    let cfg = Config::load(Some(&s.config_path()), |_| None).unwrap();
    cfg.validate().unwrap();
    Engine::new(cfg, None).unwrap()
}

fn tv_config(s: &Sandbox) {
    s.write_config(
        &format!(
            "uncertain = \"hold\"\nreview_file = {:?}",
            s.root().join("config/review.json")
        ),
        "[metadata]\nbooks_url = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"tv\"\n",
    );
}

fn vars(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn unidentified_file_is_held_then_fixed_and_undoable() {
    let s = Sandbox::new();
    tv_config(&s);
    s.file("random_video.mkv", b"video");
    s.file("random_video.en.srt", b"subs");

    let mut e = engine(&s);
    let r = e.run_all();
    assert_eq!(r.held(), 1, "{r:?}");
    assert!(s.library().is_empty());
    let item = e.review.items()[0].clone();
    assert!(matches!(item.reason, HoldReason::Unidentified(_)));
    assert_eq!(item.kind, Kind::Tv);
    assert!(s.root().join("config/review.json").exists());

    // A rescan neither duplicates nor places it; the queue survives a restart.
    drop(e);
    let mut e = engine(&s);
    let r = e.run_all();
    assert_eq!(r.held(), 1);
    assert_eq!(e.review.items().len(), 1);
    assert_eq!(e.review.items()[0].id, item.id);

    let fix = Fix {
        kind: Kind::Tv,
        vars: vars(&[("show", "My Show"), ("season", "1"), ("episode", "2")]),
        ..Default::default()
    };
    let plan = e.preview(item.id, &fix).unwrap();
    assert_eq!(plan.moves.len(), 2, "subtitle follows: {plan:?}");
    assert!(s.library().is_empty(), "preview touches nothing");

    let events = e.apply(item.id, &fix).unwrap();
    assert!(
        events
            .iter()
            .all(|ev| matches!(ev.result, EventResult::Outcome(_))),
        "{events:?}"
    );
    assert!(e.review.items().is_empty());
    assert_eq!(
        s.library(),
        [
            "My Show/Season 01/My Show - S01E02.en.srt",
            "My Show/Season 01/My Show - S01E02.mkv"
        ]
    );
    assert_eq!(e.journal.entries().len(), 2);

    // Processed now: a rescan skips it.
    let r = e.run_all();
    assert_eq!(r.held(), 0);
    drop(e);

    let o = s.afrs(&["undo"]);
    assert_ok(&o);
    assert!(s.library().is_empty(), "{:?}", s.library());
}

#[test]
fn dismissed_files_stay_alone_until_they_change() {
    let s = Sandbox::new();
    tv_config(&s);
    let f = s.file("whatever.mkv", b"1");
    let mut e = engine(&s);
    e.run_all();
    let id = e.review.items()[0].id;
    e.dismiss(id).unwrap();
    let r = e.run_all();
    assert_eq!(r.held(), 0);
    assert_eq!(r.ignored(), 1);
    assert!(e.review.items().is_empty());

    std::fs::write(&f, b"a different download").unwrap();
    let r = e.run_all();
    assert_eq!(r.held(), 1, "a changed file is looked at again");
}

#[test]
fn destination_override_is_confined_to_the_library() {
    let s = Sandbox::new();
    tv_config(&s);
    s.file("whatever.mkv", b"1");
    let mut e = engine(&s);
    e.run_all();
    let id = e.review.items()[0].id;

    let fix = |dest: &str| Fix {
        kind: Kind::Movie,
        dest: Some(dest.into()),
        ..Default::default()
    };
    for bad in ["../escape", "/etc/x", "a/../../b"] {
        assert!(e.preview(id, &fix(bad)).is_err(), "{bad}");
    }
    let out = s.output();
    let p = e.preview(id, &fix("Films/Thing (2001)/")).unwrap();
    assert_eq!(p.moves[0].1, out.join("Films/Thing (2001)/whatever.mkv"));
    let p = e.preview(id, &fix("Films/Thing (2001)")).unwrap();
    assert_eq!(p.moves[0].1, out.join("Films/Thing (2001).mkv"));
    let p = e.preview(id, &fix("Films/Thing.mkv")).unwrap();
    assert_eq!(p.moves[0].1, out.join("Films/Thing.mkv"));

    e.apply(id, &fix("Films/Thing (2001)")).unwrap();
    assert_eq!(s.library(), ["Films/Thing (2001).mkv"]);
}

#[test]
fn place_mode_keeps_the_old_behaviour() {
    let s = Sandbox::new();
    s.write_config(
        "",
        "[metadata]\nbooks_url = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"tv\"\n",
    );
    s.file("whatever.mkv", b"1");
    let mut e = engine(&s);
    let r = e.run_all();
    assert_eq!((r.held(), r.ignored()), (0, 1));
    assert!(e.review.items().is_empty());
}

#[test]
fn audiobook_folder_with_unrenderable_format_is_held_as_one_unit() {
    let s = Sandbox::new();
    s.write_config(
        "uncertain = \"hold\"",
        "[metadata]\nbooks_url = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"audiobook\"\nformat = \"{narrator}/{title}/\"\n",
    );
    s.file("Some Author/A Book/01.mp3", b"1");
    s.file("Some Author/A Book/02.mp3", b"2");
    s.file("Some Author/A Book/cover.jpg", b"3");
    let mut e = engine(&s);
    let r = e.run_all();
    assert_eq!(r.held(), 1, "{r:?}");
    let item = e.review.items()[0].clone();
    assert!(item.book_dir);
    assert_eq!(item.files.len(), 3);
    assert!(matches!(item.reason, HoldReason::Render(_)));

    let fix = Fix {
        kind: Kind::Audiobook,
        vars: vars(&[("narrator", "Jane Reader"), ("title", "A Book")]),
        ..Default::default()
    };
    e.apply(item.id, &fix).unwrap();
    assert!(e.review.items().is_empty());
    assert_eq!(
        s.library(),
        [
            "Jane Reader/A Book/01.mp3",
            "Jane Reader/A Book/02.mp3",
            "Jane Reader/A Book/cover.jpg"
        ]
    );
}

#[test]
fn cli_run_reports_held_files() {
    let s = Sandbox::new();
    tv_config(&s);
    s.file("whatever.mkv", b"1");
    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert!(stdout(&o).contains("held "), "{}", stdout(&o));
    assert!(stderr(&o).contains("1 held for review"), "{}", stderr(&o));
}

fn movie_config(s: &Sandbox, url: &str) {
    s.write_config(
        "uncertain = \"hold\"",
        &format!(
            "[metadata]\ntmdb_api_key = \"k3y\"\ntmdb_url = \"{url}\"\nbooks_url = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"movie\"\n"
        ),
    );
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn metadata_no_match_is_held_and_lookup_failure_heals() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"results": []})))
        .mount(&server)
        .await;
    let s = Sandbox::new();
    movie_config(&s, &server.uri());
    s.file("Obscure.Film.2020.1080p.mkv", b"1");

    let (s, mut e) = blocking(move || {
        let mut e = engine(&s);
        let r = e.run_all();
        assert_eq!(r.held(), 1, "{r:?}");
        (s, e)
    })
    .await;
    let item = e.review.items()[0].clone();
    assert_eq!(item.reason, HoldReason::NoMatch);
    assert_eq!(
        item.proposed.as_deref(),
        Some(
            s.output()
                .join("Obscure Film (2020)/Obscure Film (2020).mkv")
                .as_path()
        )
    );
    // Accepting the parsed values as they are places the file.
    let fix = Fix {
        kind: Kind::Movie,
        vars: item.vars.clone().into_iter().collect(),
        ..Default::default()
    };
    let (s, _) = blocking(move || {
        e.apply(item.id, &fix).unwrap();
        (s, e)
    })
    .await;
    assert_eq!(s.library(), ["Obscure Film (2020)/Obscure Film (2020).mkv"]);

    // A failing lookup is held, and retried by the next scan.
    server.reset().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    s.file("Known.Film.1999.mkv", b"2");
    let (s, e) = blocking(move || {
        let mut e = engine(&s);
        assert_eq!(e.run_all().held(), 1);
        (s, e)
    })
    .await;
    assert!(matches!(
        e.review.items()[0].reason,
        HoldReason::LookupFailed(_)
    ));

    server.reset().await;
    Mock::given(method("GET"))
        .and(path("/search/movie"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{"id": 7, "title": "Known Film", "release_date": "1999-05-01"}]
        })))
        .mount(&server)
        .await;
    let (s, e) = blocking(move || {
        let mut e = e;
        let r = e.run_all();
        assert_eq!(r.held(), 0, "{r:?}");
        (s, e)
    })
    .await;
    assert!(e.review.items().is_empty());
    assert!(
        s.library()
            .contains(&"Known Film (1999)/Known Film (1999).mkv".to_string()),
        "{:?}",
        s.library()
    );
    assert!(Path::new(&s.root().join("config/journal.jsonl")).exists());
}
