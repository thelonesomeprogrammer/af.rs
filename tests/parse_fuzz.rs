//! Parsers must never panic, whatever the file name.

use std::path::{Path, PathBuf};

use afrs::config::Kind;
use afrs::identify::{destination, identify};
use afrs::parse::{book, common, movie, tv};
use proptest::prelude::*;

fn check(rel: &Path) {
    let _ = tv::parse(rel);
    let _ = movie::parse(rel);
    let _ = book::parse(rel, false);
    let _ = book::parse(rel, true);
    if let Some(s) = rel.to_str() {
        let _ = common::clean_title(s);
        let _ = common::tags(s);
        let _ = common::split_year(s);
    }
    for kind in [
        Kind::Auto,
        Kind::Tv,
        Kind::Movie,
        Kind::Ebook,
        Kind::Audiobook,
    ] {
        let file = Path::new("/in").join(rel);
        let ident = identify(kind, &file, rel, None);
        let _ = destination(&ident, None, &file);
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, ..ProptestConfig::default() })]

    #[test]
    fn arbitrary_names(name in "\\PC{0,80}", ext in "(mkv|mp4|avi|srt|epub|m4b|mp3|)") {
        let mut rel = PathBuf::from(name.replace('/', "_"));
        if !ext.is_empty() { rel.set_extension(&ext); }
        if rel.file_name().is_some() { check(&rel); }
    }

    #[test]
    fn release_like_names(
        parts in prop::collection::vec("([A-Za-z]{1,8}|[Ss][0-9]{1,4}[Ee][0-9]{1,4}|[0-9]{1,5}|-|\\[|\\]|\\(|\\)|é|ß|日本|x|v[0-9])", 1..12),
        sep in "[ ._-]",
        dir in prop::option::of("(Season [0-9]{1,3}|[A-Za-z .]{1,12}S[0-9]{2}|Show)"),
    ) {
        let stem = parts.join(&sep);
        let mut rel = PathBuf::new();
        if let Some(d) = dir { rel.push(d); }
        rel.push(format!("{stem}.mkv"));
        check(&rel);
    }
}
