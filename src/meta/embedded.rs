//! Metadata embedded in the files themselves: EPUB package documents (OPF) and audio tags.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};
use lofty::file::TaggedFileExt;
use lofty::tag::{Accessor, ItemKey};

use crate::parse::common::re;
use crate::template::Vars;

/// Book metadata from any source (file name, embedded tags or an online lookup).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BookMeta {
    pub title: Option<String>,
    pub author: Option<String>,
    pub series: Option<String>,
    pub series_index: Option<String>,
    pub year: Option<String>,
    pub isbn: Option<String>,
    pub asin: Option<String>,
    pub narrator: Option<String>,
    pub language: Option<String>,
    /// For a book released in several parts ("Part 1 of 2"): this part's number...
    pub part: Option<String>,
    /// ...and the number of parts, when known.
    pub parts: Option<String>,
}

impl BookMeta {
    /// Fill fields that are still empty from `other`.
    pub fn fill_from(&mut self, other: BookMeta) {
        macro_rules! fill {
            ($($f:ident),*) => { $( if self.$f.is_none() { self.$f = other.$f; } )* };
        }
        fill!(
            title,
            author,
            series,
            series_index,
            year,
            isbn,
            asin,
            narrator,
            language,
            part,
            parts
        );
    }

    pub fn into_vars(self, v: &mut Vars) {
        let pairs = [
            ("title", self.title),
            ("author", self.author),
            ("series", self.series),
            ("series_index", self.series_index),
            ("year", self.year),
            ("isbn", self.isbn),
            ("asin", self.asin),
            ("narrator", self.narrator),
            ("language", self.language),
            ("part", self.part),
            ("parts", self.parts),
        ];
        for (k, val) in pairs {
            if let Some(val) = val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                v.insert(k.into(), val);
            }
        }
    }

    pub fn from_vars(v: &Vars) -> Self {
        let g = |k: &str| v.get(k).cloned();
        Self {
            title: g("title"),
            author: g("author"),
            series: g("series"),
            series_index: g("series_index"),
            year: g("year"),
            isbn: g("isbn"),
            asin: g("asin"),
            narrator: g("narrator"),
            language: g("language"),
            part: g("part"),
            parts: g("parts"),
        }
    }
}

/// Normalize an ISBN-10/13 (digits and `X` only), returning it if the checksum is valid.
pub fn normalize_isbn(s: &str) -> Option<String> {
    let d: String = s
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == 'X' || *c == 'x')
        .collect::<String>()
        .to_uppercase();
    let ok = match d.len() {
        13 if d.chars().all(|c| c.is_ascii_digit()) => {
            let sum: u32 = d
                .bytes()
                .enumerate()
                .map(|(i, b)| (b - b'0') as u32 * if i % 2 == 0 { 1 } else { 3 })
                .sum();
            sum.is_multiple_of(10)
        }
        10 => {
            let sum: u32 = d
                .bytes()
                .enumerate()
                .map(|(i, b)| {
                    let v = if b == b'X' { 10 } else { (b - b'0') as u32 };
                    v * (10 - i as u32)
                })
                .sum();
            d[..9].chars().all(|c| c.is_ascii_digit()) && sum.is_multiple_of(11)
        }
        _ => false,
    };
    ok.then_some(d)
}

/// An Audible ASIN like `B00ABCDEFG`.
pub fn find_asin(s: &str) -> Option<String> {
    re!(r"(?:^|[^A-Z0-9])(B0[0-9A-Z]{8})(?:$|[^A-Z0-9])")
        .captures(s)
        .map(|c| c[1].to_string())
}

/// An ISBN-13 (978/979) or ISBN-10 with a valid checksum.
pub fn find_isbn(s: &str) -> Option<String> {
    re!(r"(?:^|[^0-9])(97[89][0-9\-]{10,14}|[0-9][0-9\-]{8,11}[0-9Xx])(?:$|[^0-9])")
        .captures_iter(s)
        .find_map(|c| normalize_isbn(&c[1]))
}

fn decode_entities(s: &str) -> String {
    let s = re!(r"<!\[CDATA\[(.*?)\]\]>").replace_all(s, "$1");
    let s = re!(r"<[^>]+>").replace_all(&s, ""); // inline markup
    re!(r"&(#x[0-9a-fA-F]+|#[0-9]+|amp|lt|gt|quot|apos);")
        .replace_all(&s, |c: &regex::Captures| {
            let e = &c[1];
            match e {
                "amp" => "&".into(),
                "lt" => "<".into(),
                "gt" => ">".into(),
                "quot" => "\"".into(),
                "apos" => "'".into(),
                _ => {
                    let n = if let Some(h) = e.strip_prefix("#x") {
                        u32::from_str_radix(h, 16).ok()
                    } else {
                        e[1..].parse().ok()
                    };
                    n.and_then(char::from_u32)
                        .map(String::from)
                        .unwrap_or_default()
                }
            }
        })
        .trim()
        .to_string()
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let re = regex::Regex::new(&format!(
        r#"(?i)\s(?:[a-z]+:)?{name}\s*=\s*["']([^"']*)["']"#
    ))
    .ok()?;
    re.captures(tag).map(|c| decode_entities(&c[1]))
}

/// Metadata from an EPUB's OPF package document.
pub fn epub(path: &Path) -> Result<BookMeta> {
    let f = File::open(path)?;
    let mut zip = zip::ZipArchive::new(f).context("not a zip archive")?;
    let mut container = String::new();
    zip.by_name("META-INF/container.xml")?
        .read_to_string(&mut container)?;
    let opf_path = re!(r#"full-path\s*=\s*["']([^"']+)["']"#)
        .captures(&container)
        .map(|c| c[1].to_string())
        .context("container.xml has no rootfile")?;
    let mut opf = String::new();
    zip.by_name(&opf_path)?
        .take(4 << 20)
        .read_to_string(&mut opf)?;
    Ok(parse_opf(&opf))
}

/// Parse the `<metadata>` of an OPF document (EPUB 2 and 3, Calibre series tags).
pub fn parse_opf(opf: &str) -> BookMeta {
    let md = re!(r"(?is)<(?:[a-z]+:)?metadata\b.*?</(?:[a-z]+:)?metadata>")
        .find(opf)
        .map(|m| m.as_str())
        .unwrap_or(opf);
    let mut m = BookMeta::default();
    let elems = re!(r"(?is)<(dc:[a-z]+|meta)\b([^>]*?)(?:/>|>(.*?)</(?:dc:[a-z]+|meta)>)");
    let mut collection_id: Option<String> = None;
    let mut positions: Vec<(String, String)> = Vec::new();
    for c in elems.captures_iter(md) {
        let name = c[1].to_ascii_lowercase();
        let attrs = c.get(2).map(|a| a.as_str()).unwrap_or_default();
        let text = c
            .get(3)
            .map(|t| decode_entities(t.as_str()))
            .unwrap_or_default();
        match name.as_str() {
            "dc:title" if m.title.is_none() && !text.is_empty() => m.title = Some(text),
            "dc:creator" if !text.is_empty() => {
                let role = attr(attrs, "role");
                if m.author.is_none()
                    && role
                        .as_deref()
                        .is_none_or(|r| r.eq_ignore_ascii_case("aut"))
                {
                    m.author = Some(text);
                } else if role
                    .as_deref()
                    .is_some_and(|r| r.eq_ignore_ascii_case("nrt"))
                    && m.narrator.is_none()
                {
                    m.narrator = Some(text);
                }
            }
            "dc:identifier" => {
                let scheme = attr(attrs, "scheme")
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if m.isbn.is_none()
                    && (scheme == "isbn"
                        || text.to_ascii_lowercase().contains("isbn")
                        || scheme.is_empty())
                {
                    m.isbn = find_isbn(&text);
                }
                if m.asin.is_none()
                    && (scheme == "asin" || scheme == "mobi-asin" || scheme == "amazon")
                {
                    m.asin = Some(text.clone()).filter(|t| !t.is_empty());
                }
            }
            "dc:date" if m.year.is_none() => {
                m.year = re!(r"\b(1[5-9]\d{2}|20\d{2})\b")
                    .captures(&text)
                    .map(|c| c[1].to_string());
            }
            "dc:language" if m.language.is_none() && !text.is_empty() => m.language = Some(text),
            "meta" => {
                let content = attr(attrs, "content");
                match attr(attrs, "name").as_deref() {
                    Some("calibre:series") => m.series = content,
                    Some("calibre:series_index") => {
                        m.series_index = content.map(|i| i.trim_end_matches(".0").to_string());
                    }
                    _ => {}
                }
                match attr(attrs, "property").as_deref() {
                    Some("belongs-to-collection") if m.series.is_none() && !text.is_empty() => {
                        m.series = Some(text);
                        collection_id = attr(attrs, "id");
                    }
                    Some("group-position") => {
                        positions.push((attr(attrs, "refines").unwrap_or_default(), text));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if m.series_index.is_none()
        && let Some(id) = collection_id
    {
        m.series_index = positions
            .into_iter()
            .find(|(r, _)| r.trim_start_matches('#') == id)
            .map(|(_, p)| p);
    }
    m
}

/// What one audio file says about itself: book metadata from its tags, plus the track title,
/// genre and play time used to tell audiobooks from music.
#[derive(Debug, Clone, Default)]
pub struct AudioInfo {
    /// Book metadata; `title` is the album (cleaned of disc markers), never the track title.
    pub meta: BookMeta,
    /// The track title: a chapter name in a multi-file book.
    pub track_title: Option<String>,
    pub genre: Option<String>,
    pub duration: std::time::Duration,
}

/// Read the tags and play time of an audio file (ID3, MP4/M4B atoms, Vorbis comments, ...).
/// Audiobook conventions: album = book title, album artist or artist = author,
/// composer = narrator, movement name/number = series/index (as written by Audible tools).
pub fn audio_info(path: &Path) -> Result<AudioInfo> {
    use lofty::config::ParseOptions;
    use lofty::file::AudioFile;
    let tagged = lofty::probe::Probe::open(path)
        .and_then(|p| p.options(ParseOptions::new().read_cover_art(false)).read())
        .with_context(|| format!("cannot read tags of {}", path.display()))?;
    let mut info = AudioInfo {
        duration: tagged.properties().duration(),
        ..Default::default()
    };
    for tag in tagged.tags() {
        let s = |k: ItemKey| {
            tag.get_string(k)
                .map(str::to_string)
                .filter(|v| !v.trim().is_empty())
        };
        let nonempty = |v: Option<std::borrow::Cow<'_, str>>| {
            v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
        };
        let mut b = BookMeta {
            title: nonempty(tag.album()).map(|a| crate::parse::book::clean_album(&a)),
            author: s(ItemKey::AlbumArtist).or_else(|| nonempty(tag.artist())),
            series: s(ItemKey::Movement),
            series_index: s(ItemKey::MovementNumber),
            year: s(ItemKey::RecordingDate)
                .or_else(|| s(ItemKey::Year))
                .or_else(|| s(ItemKey::ReleaseDate))
                .and_then(|d| {
                    re!(r"\b(1[5-9]\d{2}|20\d{2})\b")
                        .captures(&d)
                        .map(|c| c[1].to_string())
                }),
            isbn: None,
            asin: None,
            narrator: s(ItemKey::Composer),
            language: s(ItemKey::Language),
            ..Default::default()
        };
        // ASIN/ISBN often hide in free-form or comment fields.
        for item in tag.items() {
            if let Some(t) = item.value().text() {
                if b.asin.is_none() && t.trim().len() == 10 {
                    b.asin = find_asin(t.trim());
                }
                if b.isbn.is_none() && t.len() < 40 {
                    b.isbn = find_isbn(t);
                }
            }
        }
        info.meta.fill_from(b);
        if info.track_title.is_none() {
            info.track_title = nonempty(tag.title());
        }
        if info.genre.is_none() {
            info.genre = nonempty(tag.genre());
        }
    }
    Ok(info)
}

/// Book metadata from the tags of a single-file audiobook: the album, or else the track
/// title, is the book title. See [`audio_info`].
pub fn audio(path: &Path) -> Result<BookMeta> {
    let info = audio_info(path)?;
    let mut m = info.meta;
    if m.title.is_none() {
        m.title = info.track_title;
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isbn_validation() {
        assert_eq!(
            normalize_isbn("978-0-306-40615-7").as_deref(),
            Some("9780306406157")
        );
        assert_eq!(
            normalize_isbn("0-306-40615-2").as_deref(),
            Some("0306406152")
        );
        assert_eq!(normalize_isbn("9780306406158"), None);
        assert_eq!(
            find_isbn("urn:isbn:9780306406157").as_deref(),
            Some("9780306406157")
        );
        assert_eq!(find_isbn("Some Book (2011) 1234567890"), None);
        assert_eq!(
            find_asin("Project Hail Mary [B08G9PRS1K]").as_deref(),
            Some("B08G9PRS1K")
        );
        assert_eq!(find_asin("B08G9PRS1KX"), None);
    }

    #[test]
    fn opf_epub2_with_calibre_series() {
        let opf = r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:opf="http://www.idpf.org/2007/opf">
    <dc:title>The Way of Kings</dc:title>
    <dc:creator opf:role="aut" opf:file-as="Sanderson, Brandon">Brandon Sanderson</dc:creator>
    <dc:identifier opf:scheme="uuid">3b2c-...</dc:identifier>
    <dc:identifier opf:scheme="ISBN">978-0-7653-2635-5</dc:identifier>
    <dc:date>2010-08-31T00:00:00+00:00</dc:date>
    <dc:language>en</dc:language>
    <meta name="calibre:series" content="The Stormlight Archive"/>
    <meta name="calibre:series_index" content="1.0"/>
  </metadata>
</package>"#;
        let m = parse_opf(opf);
        assert_eq!(m.title.as_deref(), Some("The Way of Kings"));
        assert_eq!(m.author.as_deref(), Some("Brandon Sanderson"));
        assert_eq!(m.isbn.as_deref(), Some("9780765326355"));
        assert_eq!(m.series.as_deref(), Some("The Stormlight Archive"));
        assert_eq!(m.series_index.as_deref(), Some("1"));
        assert_eq!(m.year.as_deref(), Some("2010"));
        assert_eq!(m.language.as_deref(), Some("en"));
    }

    #[test]
    fn opf_epub3_collection_and_entities() {
        let opf = r##"<package version="3.0"><metadata>
    <dc:title id="t">Dungeons &amp; Dragons &#8211; A Tale</dc:title>
    <dc:creator id="c1">Jane Doe</dc:creator>
    <dc:identifier id="pub">urn:isbn:9780306406157</dc:identifier>
    <meta property="belongs-to-collection" id="c01">Tales</meta>
    <meta refines="#c01" property="collection-type">series</meta>
    <meta refines="#c01" property="group-position">2</meta>
  </metadata></package>"##;
        let m = parse_opf(opf);
        assert_eq!(m.title.as_deref(), Some("Dungeons & Dragons – A Tale"));
        assert_eq!(m.author.as_deref(), Some("Jane Doe"));
        assert_eq!(m.isbn.as_deref(), Some("9780306406157"));
        assert_eq!(m.series.as_deref(), Some("Tales"));
        assert_eq!(m.series_index.as_deref(), Some("2"));
    }
}
