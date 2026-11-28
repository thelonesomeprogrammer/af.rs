//! Snapshot of how every name in `tests/fixtures/names.txt` is identified and renamed with the
//! default formats. Run `INSTA_UPDATE=always cargo test --test parse_snapshots` (or
//! `cargo insta review`) after an intended parser change and review the diff.

use std::path::Path;

use afrs::config::Kind;
use afrs::identify::{Ident, destination, identify};

#[test]
fn fixture_names() {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/names.txt"
    ))
    .unwrap();
    let mut out = String::new();
    for line in text.lines() {
        if line.starts_with("## ") {
            out.push_str(&format!("\n{line}\n"));
            continue;
        }
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let rel = Path::new(line);
        let file = Path::new("/in").join(rel);
        let ident = identify(Kind::Auto, &file, rel, None);
        let shown = match (&ident, destination(&ident, None, &file)) {
            (Ident::Ignored(why) | Ident::Unidentified(why), _) => format!("IGNORED ({why})"),
            (Ident::Matched { kind, .. }, Some(Ok(p))) => format!("[{kind}] {}", p.display()),
            (_, Some(Err(e))) => format!("ERROR {e}"),
            (_, None) => unreachable!(),
        };
        out.push_str(&format!("{line}\n    => {shown}\n"));
    }
    insta::assert_snapshot!(out);
}
