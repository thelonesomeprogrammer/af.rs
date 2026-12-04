//! Books and audiobooks: embedded metadata, folder grouping and rreading-glasses lookups.

mod common;

use std::io::Write;
use std::path::Path;

use afrs::meta::embedded;
use common::*;
use lofty::config::WriteOptions;
use lofty::tag::{Accessor, ItemKey, Tag, TagExt, TagType};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A minimal EPUB with the given OPF `<metadata>` body.
fn write_epub(path: &Path, metadata: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    z.start_file("mimetype", stored).unwrap();
    z.write_all(b"application/epub+zip").unwrap();
    z.start_file("META-INF/container.xml", stored).unwrap();
    z.write_all(
        br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
<rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
    )
    .unwrap();
    z.start_file("OEBPS/content.opf", stored).unwrap();
    write!(
        z,
        r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="2.0">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">{metadata}</metadata>
<manifest/><spine/></package>"#
    )
    .unwrap();
    z.finish().unwrap();
}

/// A tiny but valid MPEG-1 Layer III stream (silent frames), optionally with ID3v2 tags.
fn write_mp3(path: &Path, tags: Option<(&str, &str, &str)>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut frame = vec![0u8; 417];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    std::fs::write(path, frame.repeat(20)).unwrap();
    if let Some((album, artist, narrator)) = tags {
        let mut tag = Tag::new(TagType::Id3v2);
        tag.set_album(album.into());
        tag.set_artist(artist.into());
        tag.set_title("Chapter 1".into());
        tag.insert_text(ItemKey::Composer, narrator.into());
        tag.save_to_path(path, WriteOptions::default()).unwrap();
    }
}

const WAY_OF_KINGS_OPF: &str = r#"
<dc:title>The Way of Kings</dc:title>
<dc:creator opf:role="aut">Brandon Sanderson</dc:creator>
<dc:identifier opf:scheme="ISBN">9780765326355</dc:identifier>
<meta name="calibre:series" content="The Stormlight Archive"/>
<meta name="calibre:series_index" content="1"/>"#;

fn offline(s: &Sandbox, kind: &str) {
    s.write_config(
        "action = \"hardlink\"",
        &format!("[metadata]\nbooks_url = \"\"\naudible_region = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"{kind}\"\n"),
    );
}

#[test]
fn epub_fixture_metadata() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("x.epub");
    write_epub(&p, WAY_OF_KINGS_OPF);
    let m = embedded::epub(&p).unwrap();
    assert_eq!(m.title.as_deref(), Some("The Way of Kings"));
    assert_eq!(m.author.as_deref(), Some("Brandon Sanderson"));
    assert_eq!(m.isbn.as_deref(), Some("9780765326355"));
    assert_eq!(m.series.as_deref(), Some("The Stormlight Archive"));
}

#[test]
fn mp3_fixture_tags() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("ch1.mp3");
    write_mp3(&p, Some(("Project Hail Mary", "Andy Weir", "Ray Porter")));
    let m = embedded::audio(&p).unwrap();
    assert_eq!(m.title.as_deref(), Some("Project Hail Mary"));
    assert_eq!(m.author.as_deref(), Some("Andy Weir"));
    assert_eq!(m.narrator.as_deref(), Some("Ray Porter"));
}

#[test]
fn ebooks_use_embedded_metadata_over_file_names() {
    let s = Sandbox::new();
    offline(&s, "auto");
    write_epub(
        &s.input().join("random-download-123.epub"),
        WAY_OF_KINGS_OPF,
    );
    s.file("Andy Weir - The Martian (2011).mobi", b"mobi");
    s.file("junk.epub", b"not a zip");
    let o = s.afrs(&["run"]);
    assert_eq!(
        s.library(),
        [
            "Andy Weir/The Martian.mobi",
            "Brandon Sanderson/The Stormlight Archive/The Way of Kings.epub",
        ],
        "{}",
        stdout(&o)
    );
    // junk.epub has no author anywhere: reported, not guessed.
    assert!(
        stdout(&o).contains("junk.epub: variable `author` is not available"),
        "{}",
        stdout(&o)
    );
}

#[test]
fn audiobook_folder_moves_as_one_unit() {
    let s = Sandbox::new();
    offline(&s, "audiobook");
    let book = s
        .input()
        .join("Brandon Sanderson/The Stormlight Archive/01 - The Way of Kings");
    for i in 1..=10 {
        write_mp3(&book.join(format!("Chapter {i:02}.mp3")), None);
    }
    s.file(
        "Brandon Sanderson/The Stormlight Archive/01 - The Way of Kings/cover.jpg",
        b"jpg",
    );
    // A second, tagged book split into disc folders.
    let pm = s.input().join("pm");
    write_mp3(
        &pm.join("CD1/01.mp3"),
        Some(("Project Hail Mary", "Andy Weir", "Ray Porter")),
    );
    write_mp3(
        &pm.join("CD2/01.mp3"),
        Some(("Project Hail Mary", "Andy Weir", "Ray Porter")),
    );

    let o = s.afrs(&["run"]);
    assert_ok(&o);
    let lib = s.library();
    let wok: Vec<_> = lib
        .iter()
        .filter(|p| p.starts_with("Brandon Sanderson/"))
        .collect();
    assert_eq!(wok.len(), 11, "{lib:#?}");
    assert!(lib.contains(
        &"Brandon Sanderson/The Stormlight Archive/1 - The Way of Kings/Chapter 01.mp3".to_string()
    ));
    assert!(lib.contains(
        &"Brandon Sanderson/The Stormlight Archive/1 - The Way of Kings/cover.jpg".to_string()
    ));
    assert!(
        lib.contains(&"Andy Weir/Project Hail Mary/CD1/01.mp3".to_string()),
        "{lib:#?}"
    );
    assert!(lib.contains(&"Andy Weir/Project Hail Mary/CD2/01.mp3".to_string()));

    // One batch per book: a single undo removes the whole last book.
    assert_ok(&s.afrs(&["undo"]));
    let lib = s.library();
    assert_eq!(lib.len(), 11, "{lib:#?}");
}

#[test]
fn book_in_parts_shares_one_folder() {
    let s = Sandbox::new();
    offline(&s, "audiobook");
    // Part 1: the marker is in the folder name. Part 2: only in the album tag.
    let p1 = s
        .input()
        .join("Suzanne Collins - Sunrise on the Reaping (Part 1 of 2)");
    write_mp3(&p1.join("01.mp3"), None);
    write_mp3(&p1.join("02.mp3"), None);
    let p2 = s.input().join("sotr2");
    write_mp3(
        &p2.join("01.mp3"),
        Some((
            "Sunrise on the Reaping (Part 2 of 2)",
            "Suzanne Collins",
            "Jefferson White",
        )),
    );
    let o = s.afrs(&["run"]);
    assert_eq!(
        s.library(),
        [
            "Suzanne Collins/Sunrise on the Reaping/Part 1/01.mp3",
            "Suzanne Collins/Sunrise on the Reaping/Part 1/02.mp3",
            "Suzanne Collins/Sunrise on the Reaping/Part 2/01.mp3",
        ],
        "{}",
        stdout(&o)
    );

    // Ebooks get a suffix instead of a folder.
    let s = Sandbox::new();
    offline(&s, "ebook");
    s.file(
        "Suzanne Collins - Sunrise on the Reaping, Part 1.epub",
        b"x",
    );
    s.afrs(&["run"]);
    assert_eq!(
        s.library(),
        ["Suzanne Collins/Sunrise on the Reaping - Part 1.epub"]
    );
}

#[test]
fn several_m4b_files_are_separate_books() {
    let s = Sandbox::new();
    offline(&s, "auto");
    s.file("Andy Weir/Project Hail Mary.m4b", b"1");
    s.file("Andy Weir/The Martian.m4b", b"2");
    s.file("music/song.mp3", b"3");
    assert_ok(&s.afrs(&["run"]));
    assert_eq!(
        s.library(),
        [
            "Andy Weir/Project Hail Mary/Project Hail Mary.m4b",
            "Andy Weir/The Martian/The Martian.m4b"
        ]
    );
}

/// Silent mp3 frames with ID3v2 tags set by `f`.
fn write_mp3_with(path: &Path, f: impl FnOnce(&mut Tag)) {
    write_mp3(path, None);
    let mut tag = Tag::new(TagType::Id3v2);
    f(&mut tag);
    tag.save_to_path(path, WriteOptions::default()).unwrap();
}

#[test]
fn auto_picks_up_mp3_audiobooks_but_not_music() {
    let s = Sandbox::new();
    offline(&s, "auto");
    // 1. Audiobook words in the release name; untagged.
    let rel = s
        .input()
        .join("Andy Weir - Project Hail Mary (Unabridged) [64kbps]");
    write_mp3(&rel.join("01.mp3"), None);
    write_mp3(&rel.join("02.mp3"), None);
    s.file(
        "Andy Weir - Project Hail Mary (Unabridged) [64kbps]/cover.jpg",
        b"jpg",
    );
    // 2. Neutral name, audiobook genre, per-disc albums in CD folders.
    for d in 1..=2 {
        write_mp3_with(&s.input().join(format!("rip/CD{d}/01.mp3")), |t| {
            t.set_album(format!("The Martian (Disc {d:02})"));
            t.set_artist("Andy Weir".into());
            t.set_title(format!("Track {d}"));
            t.set_genre("Audiobook".into());
        });
    }
    // 3. Chapter file names.
    for i in 1..=3 {
        write_mp3(
            &s.input()
                .join(format!("Frank Herbert - Dune/Chapter {i:02}.mp3")),
            None,
        );
    }
    // 4. A lone mp3 tagged as an audiobook.
    write_mp3_with(&s.input().join("Artemis.mp3"), |t| {
        t.set_album("Artemis".into());
        t.set_artist("Andy Weir".into());
        t.set_genre("Spoken Word".into());
    });
    // Music: left alone.
    for (i, song) in ["Airbag", "Paranoid Android"].iter().enumerate() {
        write_mp3_with(
            &s.input()
                .join(format!("Radiohead - OK Computer/{:02} - {song}.mp3", i + 1)),
            |t| {
                t.set_album("OK Computer".into());
                t.set_artist("Radiohead".into());
                t.set_title((*song).into());
                t.set_genre("Rock".into());
            },
        );
    }
    write_mp3(&s.input().join("Some Song.mp3"), None);

    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert_eq!(
        s.library(),
        [
            "Andy Weir/Artemis/Artemis.mp3",
            "Andy Weir/Project Hail Mary/01.mp3",
            "Andy Weir/Project Hail Mary/02.mp3",
            "Andy Weir/Project Hail Mary/cover.jpg",
            "Andy Weir/The Martian/CD1/01.mp3",
            "Andy Weir/The Martian/CD2/01.mp3",
            "Frank Herbert/Dune/Chapter 01.mp3",
            "Frank Herbert/Dune/Chapter 02.mp3",
            "Frank Herbert/Dune/Chapter 03.mp3",
        ],
        "{}",
        stdout(&o)
    );
}

#[test]
fn chapter_track_titles_do_not_name_the_book() {
    let s = Sandbox::new();
    offline(&s, "audiobook");
    // Artist but no album: the track titles are chapters, the folder names the book.
    for i in 1..=2 {
        write_mp3_with(
            &s.input().join(format!(
                "Project Hail Mary - Narrated by Ray Porter/{i:02}.mp3"
            )),
            |t| {
                t.set_artist("Andy Weir".into());
                t.set_title(format!("Chapter {i}"));
            },
        );
    }
    let o = s.afrs(&["run"]);
    assert_eq!(
        s.library(),
        [
            "Andy Weir/Project Hail Mary/01.mp3",
            "Andy Weir/Project Hail Mary/02.mp3"
        ],
        "{}",
        stdout(&o)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readinglasses_isbn_redirect_chain() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/book/isbn/9780765326355"))
        .respond_with(ResponseTemplate::new(303).insert_header("Location", "/book/7235533"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/book/7235533"))
        .respond_with(
            ResponseTemplate::new(303).insert_header("Location", "/author/38550?edition=7235533"),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/author/38550"))
        .and(query_param("edition", "7235533"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ForeignId": 38550,
            "Name": "Brandon Sanderson",
            "Works": [{
                "ForeignId": 8134945,
                "Title": "The Way of Kings (The Stormlight Archive, #1)",
                "ReleaseDate": "2010-08-31T00:00:00Z",
                "Series": [{
                    "ForeignId": 49075,
                    "Title": "The Stormlight Archive",
                    "LinkItems": [{"ForeignWorkId": 8134945, "PositionInSeries": "1", "SeriesPosition": 1, "Primary": true}]
                }]
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let s = Sandbox::new();
    s.write_config(
        "action = \"copy\"",
        &format!(
            "[metadata]\nbooks_url = \"{}\"\naudible_region = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"ebook\"\nformat = \"{{author}}/{{series}} {{series_index}} - {{title}} ({{year}})\"\n",
            server.uri()
        ),
    );
    // Sloppy embedded title; the ISBN finds the canonical record.
    write_epub(
        &s.input().join("wok.epub"),
        r#"<dc:title>way of kings, the</dc:title><dc:identifier>urn:isbn:9780765326355</dc:identifier>"#,
    );
    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert_eq!(
        s.library(),
        ["Brandon Sanderson/The Stormlight Archive 1 - The Way of Kings (2010).epub"],
        "{}",
        stderr(&o)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readinglasses_search_for_audiobook() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "Project Hail Mary Andy Weir"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"author": {"id": 6540057}, "bookId": 54493401, "workId": 1},
            {"author": {"id": 6540057}, "bookId": 54493402, "workId": 2}
        ])))
        .expect(1)
        .mount(&server)
        .await;
    // The first hit is a different book; it must be skipped.
    Mock::given(method("GET"))
        .and(path("/work/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ForeignId": 1, "Title": "A Study Guide", "Authors": [{"Name": "Someone Else"}]
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/work/2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ForeignId": 2, "Title": "Project Hail Mary", "ReleaseDate": "2021-05-04",
            "Authors": [{"Name": "Andy Weir"}], "Series": []
        })))
        .expect(1)
        .mount(&server)
        .await;

    let s = Sandbox::new();
    s.write_config(
        "action = \"copy\"",
        &format!(
            "[metadata]\nbooks_url = \"{}\"\naudible_region = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"audiobook\"\nformat = \"{{author}}/{{title}} ({{year}})/\"\n",
            server.uri()
        ),
    );
    s.file("andy weir - project hail mary.m4b", b"m4b");
    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert_eq!(
        s.library(),
        ["Andy Weir/Project Hail Mary (2021)/andy weir - project hail mary.m4b"],
        "{}",
        stderr(&o)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn complete_embedded_metadata_is_placed_without_a_lookup_match() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let s = Sandbox::new();
    s.write_config(
        "action = \"copy\"\nuncertain = \"hold\"",
        &format!(
            "[metadata]\nbooks_url = \"{}\"\naudible_region = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"auto\"\n",
            server.uri()
        ),
    );
    // Tags name author and title: placed although the lookup fails.
    write_epub(&s.input().join("kings.epub"), WAY_OF_KINGS_OPF);
    let book = s.input().join("Dune Audiobook");
    write_mp3(
        &book.join("01.mp3"),
        Some(("Dune", "Frank Herbert", "Scott Brick")),
    );
    write_mp3(
        &book.join("02.mp3"),
        Some(("Dune", "Frank Herbert", "Scott Brick")),
    );
    // Only the file name names this book: still held for review.
    write_epub(&s.input().join("Ann Leckie - Ancillary Justice.epub"), "");

    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert!(stderr(&o).contains("1 held for review"), "{}", stderr(&o));
    assert_eq!(
        s.library(),
        [
            "Brandon Sanderson/The Stormlight Archive/The Way of Kings.epub",
            "Frank Herbert/Dune/01.mp3",
            "Frank Herbert/Dune/02.mp3",
        ],
        "{}",
        stderr(&o)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readinglasses_asin_404_and_null_lists_fall_through_to_search() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/book/asin/B076PQ2YBK"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search"))
        .and(query_param("q", "Oathbringer Brandon Sanderson"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([{"workId": 3}])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/work/3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ForeignId": 3, "Title": "Oathbringer", "ReleaseDate": "2017-11-14",
            "Authors": [{"Name": "Brandon Sanderson", "Works": null}], "Series": null
        })))
        .expect(1)
        .mount(&server)
        .await;

    let s = Sandbox::new();
    s.write_config(
        "action = \"copy\"",
        &format!(
            "[metadata]\nbooks_url = \"{}\"\naudible_region = \"\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"audiobook\"\nformat = \"{{author}}/{{title}} ({{year}})/\"\n",
            server.uri()
        ),
    );
    // The author tag also names the narrators.
    s.file(
        "Brandon Sanderson, Michael Kramer - Oathbringer [B076PQ2YBK].m4b",
        b"m4b",
    );
    let o = s.afrs(&["run"]);
    assert_ok(&o);
    assert_eq!(
        s.library(),
        [
            "Brandon Sanderson/Oathbringer (2017)/Brandon Sanderson, Michael Kramer - Oathbringer [B076PQ2YBK].m4b"
        ],
        "{}",
        stderr(&o)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audible_search_for_numbered_m4b_parts() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/1.0/catalog/products"))
        .and(query_param("title", "Oathbringer"))
        .and(query_param("author", "Brandon Sanderson"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "products": [{
                "asin": "B076PQ2YBK", "title": "Oathbringer", "format_type": "unabridged",
                "authors": [{"name": "Brandon Sanderson"}],
                "narrators": [{"name": "Michael Kramer"}, {"name": "Kate Reading"}],
                "series": [{"title": "The Stormlight Archive", "sequence": "3"}],
                "release_date": "2017-11-14"
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    // The book server is not asked once Audible has matched.
    Mock::given(method("GET"))
        .and(path("/search"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;

    let s = Sandbox::new();
    s.write_config(
        "action = \"copy\"\nuncertain = \"hold\"",
        &format!(
            "[metadata]\nbooks_url = \"{0}\"\naudible_region = \"{0}\"\n\n[[watch]]\ninput = \"$IN\"\noutput = \"$OUT\"\nkind = \"auto\"\nformat = \"{{author}}/{{series}}/{{series_index}} - {{title}} ({{year}})/\"\n",
            server.uri()
        ),
    );
    let dir = "Brandon Sanderson - Oathbringer.M4B";
    for i in 1..=12 {
        s.file(&format!("{dir}/{i:03} - Oathbringer.m4b"), b"m4b");
    }
    s.file(&format!("{dir}/Oathbringer.jpg"), b"jpg");
    let o = s.afrs(&["run"]);
    assert_ok(&o);
    let lib = s.library();
    assert_eq!(lib.len(), 13, "{lib:?}\n{}", stderr(&o));
    let base = "Brandon Sanderson/The Stormlight Archive/3 - Oathbringer (2017)";
    assert!(lib.iter().all(|f| f.starts_with(base)), "{lib:?}");
    assert!(
        lib.contains(&format!("{base}/012 - Oathbringer.m4b")),
        "{lib:?}"
    );
}
