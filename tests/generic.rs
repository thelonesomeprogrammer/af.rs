//! End-to-end tests of the generic kind: regex captures, actions, the journal and undo.

mod common;

use std::os::unix::fs::MetadataExt;

use common::*;

const WATCH: &str = r#"
[[watch]]
input = "$IN"
output = "$OUT"
kind = "generic"
match = '(?i)^invoice_(\d{4})-(?P<month>\d{2})'
format = "{1}/{month}/{original_name}"
"#;

fn sandbox(general: &str) -> Sandbox {
    let s = Sandbox::new();
    s.write_config(general, WATCH);
    s.file("invoice_2024-03_acme.pdf", b"march");
    s.file("nested/INVOICE_2023-12.pdf", b"december");
    s.file("holiday.jpg", b"not an invoice");
    s.file("big.mkv.part", b"incomplete");
    s.file(".hidden_invoice_2024-01.pdf", b"hidden");
    s
}

#[test]
fn dry_run_changes_nothing() {
    let s = sandbox("action = \"hardlink\"");
    let o = s.afrs(&["run", "--action", "test"]);
    assert_ok(&o);
    let out = stdout(&o);
    assert!(
        out.contains("library/2024/03/invoice_2024-03_acme.pdf"),
        "{out}"
    );
    assert!(out.contains("library/2023/12/INVOICE_2023-12.pdf"), "{out}");
    assert!(!s.output().exists());
    assert!(
        !s.journal().exists(),
        "a dry run must not create the journal"
    );
}

#[test]
fn hardlink_run_rerun_and_undo() {
    let s = sandbox("action = \"hardlink\"");
    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert_eq!(
        s.library(),
        [
            "2023/12/INVOICE_2023-12.pdf",
            "2024/03/invoice_2024-03_acme.pdf"
        ]
    );
    let src = s.input().join("invoice_2024-03_acme.pdf");
    let dst = s.output().join("2024/03/invoice_2024-03_acme.pdf");
    assert_eq!(
        std::fs::metadata(&src).unwrap().ino(),
        std::fs::metadata(&dst).unwrap().ino()
    );
    assert_eq!(
        std::fs::read_to_string(s.journal())
            .unwrap()
            .lines()
            .count(),
        2
    );
    assert!(stderr(&o).contains("2 done"), "{}", stderr(&o));

    // A second run is a no-op.
    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert!(
        stderr(&o).contains("0 done") && stderr(&o).contains("2 skipped"),
        "{}",
        stderr(&o)
    );
    assert_eq!(
        std::fs::read_to_string(s.journal())
            .unwrap()
            .lines()
            .count(),
        2
    );

    // Undo reverts the most recent batch, then the rest.
    let o = s.afrs(&["undo"]);
    assert_ok(&o);
    assert_eq!(s.library().len(), 1);
    let o = s.afrs(&["undo", "--last", "10"]);
    assert_ok(&o);
    assert!(s.library().is_empty());
    assert!(s.output().exists(), "the library root itself is kept");
    assert!(src.exists(), "sources are untouched");
    assert_eq!(std::fs::metadata(&src).unwrap().nlink(), 1);
    assert!(stdout(&s.afrs(&["undo"])).contains("nothing to undo"));
}

#[test]
fn copy_with_rename_suffix_does_not_duplicate_on_rerun() {
    let s = sandbox("action = \"copy\"\nconflict = \"rename_suffix\"");
    assert_ok(&s.afrs(&["run"]));
    assert_ok(&s.afrs(&["run"]));
    assert_eq!(s.library().len(), 2, "{:?}", s.library());
}

#[test]
fn move_and_undo_restores_sources() {
    let s = sandbox("action = \"move\"");
    assert_ok(&s.afrs(&["run"]));
    assert!(!s.input().join("invoice_2024-03_acme.pdf").exists());
    assert_ok(&s.afrs(&["undo", "--last", "2"]));
    assert_eq!(
        std::fs::read(s.input().join("invoice_2024-03_acme.pdf")).unwrap(),
        b"march"
    );
    assert_eq!(
        std::fs::read(s.input().join("nested/INVOICE_2023-12.pdf")).unwrap(),
        b"december"
    );
}

#[test]
fn run_specific_path_and_outside_path() {
    let s = sandbox("action = \"copy\"");
    let o = s.afrs(&["run", s.input().join("nested").to_str().unwrap()]);
    assert_ok(&o);
    assert_eq!(s.library(), ["2023/12/INVOICE_2023-12.pdf"]);
    let o = s.afrs(&["run", "/etc"]);
    assert!(!o.status.success());
    assert!(stderr(&o).contains("not inside any configured watch input"));
}

#[test]
fn conflict_skip_reports_existing_destination() {
    let s = sandbox("action = \"copy\"");
    std::fs::create_dir_all(s.output().join("2024/03")).unwrap();
    std::fs::write(
        s.output().join("2024/03/invoice_2024-03_acme.pdf"),
        b"other",
    )
    .unwrap();
    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert!(stdout(&o).contains("destination exists"), "{}", stdout(&o));
    assert_eq!(
        std::fs::read(s.output().join("2024/03/invoice_2024-03_acme.pdf")).unwrap(),
        b"other"
    );
}
