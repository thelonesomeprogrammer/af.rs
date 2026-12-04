//! Manual import: any file or folder in a watch input, placed with the user's own metadata.

mod common;

use afrs::config::{Config, Kind};
use afrs::pipeline::{Engine, Fix};
use afrs::review::HoldReason;
use common::*;

fn books_config(s: &Sandbox) {
    s.write_config(
        "uncertain = \"hold\"",
        "[metadata]\nbooks_url = \"\"\naudible_region = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"auto\"\n",
    );
}

fn engine(s: &Sandbox) -> Engine {
    let cfg = Config::load(Some(&s.config_path()), |_| None).unwrap();
    cfg.validate().unwrap();
    Engine::new(cfg, None).unwrap()
}

fn vars(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn import_a_book_with_my_own_data() {
    let s = Sandbox::new();
    books_config(&s);
    let f = s.file("scan_0042.pdf", b"pdf");
    let e = engine(&s);
    let fix = Fix {
        kind: Kind::Ebook,
        vars: vars(&[
            ("title", "The Lost Book"),
            ("author", "Jane Doe"),
            ("series", "Saga"),
        ]),
        ..Default::default()
    };
    let (plan, events) = e.import(&f, &fix).unwrap();
    assert_eq!(plan.moves.len(), 1);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(s.library(), ["Jane Doe/Saga/The Lost Book.pdf"]);

    // Journaled: a rescan leaves it alone.
    let r = e.run_all();
    assert_eq!(r.done(), 0);

    // Importing it again with new details replaces the earlier placement.
    let fix = Fix {
        kind: Kind::Ebook,
        vars: vars(&[("title", "The Found Book"), ("author", "Jane Doe")]),
        ..Default::default()
    };
    e.import(&f, &fix).unwrap();
    assert_eq!(s.library(), ["Jane Doe/The Found Book.pdf"]);
    let batches: Vec<u64> = e.journal().entries().iter().map(|j| j.batch).collect();
    assert_eq!(batches.len(), 1, "{batches:?}");
}

#[test]
fn reimport_by_hand_undoes_the_old_placement_only_on_apply() {
    for action in ["hardlink", "move"] {
        let s = Sandbox::new();
        s.write_config(
            &format!("uncertain = \"hold\"\naction = \"{action}\""),
            "[metadata]\nbooks_url = \"\"\naudible_region = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"auto\"\n",
        );
        let f = s.file("Some Author - Some Title.epub", b"book");
        let e = engine(&s);
        assert_eq!(e.run_all().done(), 1);
        assert_eq!(s.library(), ["Some Author/Some Title.epub"], "{action}");
        // With `move` the source is gone from the watch folder: nothing to import again.
        if action == "move" {
            assert!(e.add_manual(&f, None).is_err());
            continue;
        }

        // Added again by hand, then cancelled: the library is untouched.
        let id = e.add_manual(&f, None).unwrap();
        let item = e.review().get(id).unwrap().clone();
        assert_eq!(e.previous_placements(&item).len(), 1);
        e.dismiss(id).unwrap();
        assert_eq!(s.library(), ["Some Author/Some Title.epub"]);

        // Added again and applied: the old placement is replaced by the new one.
        let id = e.add_manual(&f, None).unwrap();
        let fix = Fix {
            kind: Kind::Ebook,
            vars: vars(&[("title", "Right Title"), ("author", "Right Author")]),
            ..Default::default()
        };
        e.apply(id, &fix).unwrap();
        assert!(e.review().items().is_empty());
        assert_eq!(s.library(), ["Right Author/Right Title.epub"]);
        assert_eq!(e.journal().entries().len(), 1);

        // A bad fix fails before anything is undone.
        let id = e.add_manual(&f, None).unwrap();
        let bad = Fix {
            kind: Kind::Ebook,
            vars: vec![],
            ..Default::default()
        };
        assert!(e.apply(id, &bad).is_err());
        assert_eq!(s.library(), ["Right Author/Right Title.epub"]);
    }
}

#[test]
fn import_releases_a_held_item_and_rejects_outside_paths() {
    let s = Sandbox::new();
    s.write_config(
        "uncertain = \"hold\"",
        "[metadata]\nbooks_url = \"\"\naudible_region = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"tv\"\n",
    );
    let f = s.file("random_video.mkv", b"1");
    let e = engine(&s);
    assert_eq!(e.run_all().held(), 1);
    let fix = Fix {
        kind: Kind::Movie,
        vars: vars(&[("title", "Home Movie"), ("year", "1999")]),
        ..Default::default()
    };
    e.import(&f, &fix).unwrap();
    assert!(e.review().items().is_empty());
    assert_eq!(s.library(), ["Home Movie (1999)/Home Movie (1999).mkv"]);

    let outside = s.root().join("elsewhere.mkv");
    std::fs::write(&outside, b"x").unwrap();
    let err = e.import(&outside, &fix).unwrap_err().to_string();
    assert!(
        err.contains("not inside any configured watch input"),
        "{err}"
    );
    let err = e
        .import(&s.input().join("x/../random_video.mkv"), &fix)
        .unwrap_err()
        .to_string();
    assert!(err.contains(".."), "{err}");
}

#[test]
fn added_item_waits_in_the_queue_and_is_fixed_like_a_held_one() {
    let s = Sandbox::new();
    books_config(&s);
    // Identified fine automatically, but the user wants different data.
    let f = s.file("Some Author - Some Title.epub", b"not really an epub");
    let e = engine(&s);
    let id = e.add_manual(&f, None).unwrap();
    let item = e.review().get(id).unwrap().clone();
    assert_eq!(item.reason, HoldReason::Manual);
    assert_eq!(item.kind, Kind::Ebook);
    assert_eq!(
        item.vars.get("title").map(String::as_str),
        Some("Some Title")
    );

    // While it waits, automatic processing leaves it alone.
    let r = e.run_all();
    assert_eq!((r.done(), r.held()), (0, 1), "{r:?}");
    assert!(s.library().is_empty());

    let fix = Fix {
        kind: Kind::Ebook,
        vars: vars(&[("title", "Real Title"), ("author", "Real Author")]),
        ..Default::default()
    };
    e.apply(id, &fix).unwrap();
    assert!(e.review().items().is_empty());
    assert_eq!(s.library(), ["Real Author/Real Title.epub"]);
}

#[test]
fn cancelling_an_added_item_does_not_dismiss_the_file() {
    let s = Sandbox::new();
    books_config(&s);
    let f = s.file("Some Author - Some Title.epub", b"x");
    let e = engine(&s);
    let id = e.add_manual(&f, None).unwrap();
    e.dismiss(id).unwrap();
    assert!(e.review().items().is_empty());
    let r = e.run_all();
    assert_eq!(r.done(), 1, "back to automatic processing: {r:?}");
}

#[test]
fn a_folder_is_imported_as_one_unit() {
    let s = Sandbox::new();
    books_config(&s);
    s.file("rip/disc1/track01.mp3", b"1");
    s.file("rip/disc1/track02.mp3", b"2");
    s.file("rip/cover.jpg", b"3");
    s.file("rip/track.mp3.part", b"partial");
    let e = engine(&s);
    let id = e.add_manual(&s.input().join("rip"), None).unwrap();
    let item = e.review().get(id).unwrap().clone();
    assert!(item.book_dir);
    assert_eq!(item.files.len(), 3);
    assert_eq!(item.kind, Kind::Audiobook);

    let fix = Fix {
        kind: Kind::Audiobook,
        vars: vars(&[("title", "Family Stories"), ("author", "Grandpa")]),
        ..Default::default()
    };
    e.apply(id, &fix).unwrap();
    assert_eq!(
        s.library(),
        [
            "Grandpa/Family Stories/cover.jpg",
            "Grandpa/Family Stories/disc1/track01.mp3",
            "Grandpa/Family Stories/disc1/track02.mp3"
        ]
    );
}

#[test]
fn cli_import() {
    let s = Sandbox::new();
    books_config(&s);
    let f = s.file("Wrong Author - Wrong Title.epub", b"x");
    let p = f.to_str().unwrap();

    // Dry run first: detected values are kept unless overridden.
    let o = s.afrs(&["import", p, "--set", "author=Jane Doe", "--action", "test"]);
    assert_ok(&o);
    assert!(
        stdout(&o).contains("Jane Doe/Wrong Title.epub"),
        "{}",
        stdout(&o)
    );
    assert!(s.library().is_empty());

    let o = s.afrs(&[
        "import",
        p,
        "-k",
        "ebook",
        "-s",
        "author=Jane Doe",
        "-s",
        "title=Right Title",
        "-s",
        "series_index=2",
    ]);
    assert_ok(&o);
    assert_eq!(s.library(), ["Jane Doe/Right Title.epub"]);

    let o = s.afrs(&["import", p, "-s", "title"]);
    assert!(!o.status.success());
}
