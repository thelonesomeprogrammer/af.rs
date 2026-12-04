//! Sidecars (subtitles, nfo, artwork) follow their main file.

mod common;

use common::*;

fn sandbox() -> Sandbox {
    let s = Sandbox::new();
    s.write_config(
        "action = \"hardlink\"\nconflict = \"rename_suffix\"",
        "[metadata]\nbooks_url = \"\"\naudible_region = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"auto\"\n",
    );
    s
}

#[test]
fn movie_sidecars_and_release_subs_folder() {
    let s = sandbox();
    let d = "Inception.2010.1080p.BluRay.x264-GRP";
    s.file(
        &format!("{d}/Inception.2010.1080p.BluRay.x264-GRP.mkv"),
        b"video",
    );
    s.file(
        &format!("{d}/Inception.2010.1080p.BluRay.x264-GRP.en.srt"),
        b"en",
    );
    s.file(
        &format!("{d}/Inception.2010.1080p.BluRay.x264-GRP.eng.forced.srt"),
        b"forced",
    );
    s.file(
        &format!("{d}/Inception.2010.1080p.BluRay.x264-GRP.nfo"),
        b"nfo",
    );
    s.file(&format!("{d}/Subs/2_English.srt"), b"en2");
    s.file(&format!("{d}/Subs/3_English (SDH).srt"), b"sdh");
    s.file(&format!("{d}/Subs/4_Spanish.srt"), b"es");
    s.file(&format!("{d}/poster.jpg"), b"jpg");
    s.file(&format!("{d}/sample.mkv"), b"sample");
    s.file("Unrelated.Movie.2011.en.srt", b"orphan");

    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert_eq!(
        s.library(),
        [
            "Inception (2010)/Inception (2010).en.2.srt",
            "Inception (2010)/Inception (2010).en.sdh.srt",
            "Inception (2010)/Inception (2010).en.srt",
            "Inception (2010)/Inception (2010).eng.forced.srt",
            "Inception (2010)/Inception (2010).es.srt",
            "Inception (2010)/Inception (2010).mkv",
            "Inception (2010)/Inception (2010).nfo",
            "Inception (2010)/poster.jpg",
        ],
        "{}",
        stdout(&o)
    );
    // The language tag survives, and the content is the right one.
    assert_eq!(
        std::fs::read(s.output().join("Inception (2010)/Inception (2010).en.srt")).unwrap(),
        b"en"
    );
    assert_eq!(
        std::fs::read(
            s.output()
                .join("Inception (2010)/Inception (2010).en.2.srt")
        )
        .unwrap(),
        b"en2"
    );

    // Main file and sidecars share one batch.
    assert_ok(&s.afrs(&["undo"]));
    assert!(s.library().is_empty(), "{:?}", s.library());
}

#[test]
fn tv_pack_sidecars_stay_with_their_episode() {
    let s = sandbox();
    let d = "Show.Name.S01.1080p.WEB-DL";
    s.file(&format!("{d}/Show.Name.S01E01.1080p.WEB-DL.mkv"), b"e1");
    s.file(
        &format!("{d}/Show.Name.S01E01.1080p.WEB-DL.en.srt"),
        b"e1-en",
    );
    s.file(&format!("{d}/Show.Name.S01E02.1080p.WEB-DL.mkv"), b"e2");
    s.file(
        &format!("{d}/Subs/Show.Name.S01E02.1080p.WEB-DL/2_English.srt"),
        b"e2-en",
    );
    s.file(
        &format!("{d}/Subs/Show.Name.S01E03.1080p.WEB-DL/2_English.srt"),
        b"e3-en",
    );
    s.file(&format!("{d}/poster.jpg"), b"not for episodes");
    assert_ok(&s.afrs(&["run"]));
    assert_eq!(
        s.library(),
        [
            "Show Name/Season 01/Show Name - S01E01.en.srt",
            "Show Name/Season 01/Show Name - S01E01.mkv",
            "Show Name/Season 01/Show Name - S01E02.en.srt",
            "Show Name/Season 01/Show Name - S01E02.mkv",
        ]
    );
    assert_eq!(
        std::fs::read(
            s.output()
                .join("Show Name/Season 01/Show Name - S01E02.en.srt")
        )
        .unwrap(),
        b"e2-en"
    );
}

#[test]
fn ebook_sidecar_opf_and_dry_run() {
    let s = sandbox();
    s.file("Andy Weir - The Martian.mobi", b"mobi");
    s.file("Andy Weir - The Martian.opf", b"opf");
    s.file("Andy Weir - The Martian.jpg", b"jpg");
    let o = s.afrs(&["run", "--action", "test"]);
    assert_ok(&o);
    let out = stdout(&o);
    assert!(out.contains("Andy Weir/The Martian.opf"), "{out}");
    assert!(out.contains("Andy Weir/The Martian.jpg"), "{out}");
    assert!(!s.output().exists());
}
