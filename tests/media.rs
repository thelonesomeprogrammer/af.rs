//! End-to-end: a mixed download folder with `kind = "auto"` produces the expected library.

mod common;

use common::*;

#[test]
fn auto_kind_builds_tv_and_movie_library() {
    let s = Sandbox::new();
    s.write_config(
        "action = \"hardlink\"",
        "[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"auto\"\n",
    );
    s.file(
        "The.Office.US.S02E05.Halloween.720p.WEB-DL.x264-GRP.mkv",
        b"1",
    );
    s.file("Breaking.Bad.S03.1080p.BluRay.x264-GRP/E07.mkv", b"2");
    s.file(
        "Breaking.Bad.S03.1080p.BluRay.x264-GRP/Sample/sample.mkv",
        b"x",
    );
    s.file("Friends.S01E01E02.720p.BluRay.mkv", b"3");
    s.file(
        "The.Daily.Show.2024.05.01.Guest.Name.720p.WEB.h264-GRP.mkv",
        b"4",
    );
    s.file(
        "[SubsPlease] Sousou no Frieren - 05 (1080p) [ABCD1234].mkv",
        b"5",
    );
    s.file(
        "Inception.2010.1080p.BluRay.x264-GRP/grp-inception-1080p.mkv",
        b"6",
    );
    s.file("Inception.2010.1080p.BluRay.x264-GRP/inception.nfo", b"nfo");
    s.file("The.Matrix.1999.1080p.BluRay.x264-GRP.mkv", b"7");
    s.file("notes.txt", b"ignored");

    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert_eq!(
        s.library(),
        [
            "Breaking Bad/Season 03/Breaking Bad - S03E07.mkv",
            "Friends/Season 01/Friends - S01E01-E02.mkv",
            "Inception (2010)/Inception (2010).mkv",
            "Sousou no Frieren/Sousou no Frieren - 05.mkv",
            "The Daily Show/Season 2024/The Daily Show - 2024-05-01 - Guest Name.mkv",
            "The Matrix (1999)/The Matrix (1999).mkv",
            "The Office US/Season 02/The Office US - S02E05 - Halloween.mkv",
        ]
    );
}

#[test]
fn tv_watch_ignores_movies_and_custom_format_applies() {
    let s = Sandbox::new();
    s.write_config(
        "action = \"copy\"",
        "[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"tv\"\nformat = \"{show:sort}/S{season:02}/{show} {season}x{episode:02}[ {resolution}]\"\n",
    );
    s.file(
        "The.Office.US.S02E05.Halloween.720p.WEB-DL.x264-GRP.mkv",
        b"1",
    );
    s.file("The.Matrix.1999.1080p.BluRay.x264-GRP.mkv", b"2");
    assert_ok(&s.afrs(&["run"]));
    assert_eq!(
        s.library(),
        ["Office US, The/S02/The Office US 2x05 720p.mkv"]
    );
}

#[test]
fn missing_variable_in_custom_format_is_reported() {
    let s = Sandbox::new();
    s.write_config("action = \"copy\"", "[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"movie\"\nformat = \"{title} ({year})\"\n");
    s.file("Some.Movie.1080p.WEB-DL.mkv", b"1");
    let o = s.afrs(&["run"]);
    assert!(!o.status.success());
    assert!(
        stdout(&o).contains("variable `year` is not available"),
        "{}",
        stdout(&o)
    );
}
