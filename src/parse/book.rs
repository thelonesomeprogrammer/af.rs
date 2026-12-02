//! Book and audiobook names: `Author - Title`, `Author - Series 03 - Title`,
//! `Title (Series #3)`, `Title by Author`, and `Author/Series/01 - Title/` folder layouts.
//! Books split into parts (`Title (Part 1 of 2)`, `Title - Pt 2`) carry `part`/`parts`.

use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::common::{clean_title, fix_case, re};
use crate::meta::embedded::{BookMeta, find_asin, find_isbn};

fn tidy(s: &str) -> String {
    let s = s.trim();
    // Scene-style dotted names have no spaces; real titles keep their dots ("Mr. Mercedes").
    if !s.contains(' ') {
        return clean_title(s);
    }
    let s = s.replace('_', " ");
    let s = re!(r"\s+").replace_all(&s, " ");
    fix_case(s.trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | ',' | '~')))
}

fn part_number(s: &str) -> Option<String> {
    const WORDS: [&str; 12] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
        "twelve",
    ];
    let s = s.trim().to_ascii_lowercase();
    if let Some(i) = WORDS.iter().position(|w| *w == s) {
        return Some((i + 1).to_string());
    }
    let n: u32 = s.parse().ok()?;
    (n > 0).then(|| n.to_string())
}

/// Split a "part N [of M]" marker off a book name or title: `Sunrise on the Reaping (Part 1 of
/// 2)`, `Title [Pt. 2]`, `Title, Part Two`, `Title - Part 1 - Author`, `Title (1 of 2)`.
/// Returns the name without the marker, the part and the number of parts. A name that is
/// nothing but a marker (`Part 01`, a chapter file) is left alone.
pub fn split_part(name: &str) -> Option<(String, String, Option<String>)> {
    const N: &str = r"(\d{1,2}|one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve)";
    static BRACKETED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
        r"(?i)[\s._]*[(\[]\s*(?:(?:part|pt\.?)[\s._]*{N}(?:[\s._]*(?:of|/)[\s._]*{N})?|(\d{{1,2}})\s*of\s*(\d{{1,2}}))\s*[)\]]"
        ))
        .unwrap()
    });
    // Unbracketed: only at the end, or before " - ", " by ", "(" or "[".
    static BARE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
        r"(?i)(?:\s*[-,:]\s*|[\s._]+)(?:part|pt\.?)[\s._]*{N}(?:[\s._]*(?:of|/)[\s._]*{N})?(\s*$|\s+-\s|\s+by\s|\s*[(\[])"
        ))
        .unwrap()
    });
    let (rest, part, parts) = if let Some(c) = BRACKETED.captures(name) {
        let whole = c.get(0).unwrap();
        let part = c.get(1).or(c.get(3)).map(|m| m.as_str())?;
        let parts = c.get(2).or(c.get(4)).map(|m| m.as_str());
        let rest = format!("{}{}", &name[..whole.start()], &name[whole.end()..]);
        (rest, part, parts)
    } else {
        let c = BARE.captures(name)?;
        let whole = c.get(0).unwrap();
        let rest = format!(
            "{}{}{}",
            &name[..whole.start()],
            &c[3],
            &name[whole.end()..]
        );
        (rest, c.get(1)?.as_str(), c.get(2).map(|m| m.as_str()))
    };
    let rest = rest.trim().to_string();
    if !rest.chars().any(char::is_alphabetic) {
        return None;
    }
    let part = part_number(part)?;
    let parts = parts.and_then(part_number);
    if parts
        .as_deref()
        .is_some_and(|t| t.parse::<u32>().unwrap() < part.parse().unwrap())
    {
        return None;
    }
    Some((rest, part, parts))
}

/// Move a part marker from the title into `part`/`parts` (for titles from embedded tags, which
/// often read `Title (Part 1 of 2)`). Parts already known are kept.
pub fn take_part(m: &mut BookMeta) {
    if let Some((title, part, parts)) = m.title.as_deref().and_then(split_part) {
        m.title = Some(title);
        if m.part.is_none() {
            m.part = Some(part);
            m.parts = parts;
        } else if m.parts.is_none() {
            m.parts = parts;
        }
    }
}

/// Split a narrator credit off a release name: `(Narrated by Ray Porter)`, `[Read by X]`,
/// `Title - Narrated by X`, `Title, read by X (2021)`. Returns the name without it.
pub fn split_narrator(name: &str) -> Option<(String, String)> {
    if let Some(c) =
        re!(r"(?i)[\s,]*[(\[]\s*(?:narrated|read)\s+by\s+([^)\]]+?)\s*[)\]]").captures(name)
    {
        let whole = c.get(0).unwrap();
        let rest = format!("{} {}", &name[..whole.start()], &name[whole.end()..]);
        return Some((rest.trim().to_string(), tidy(&c[1])));
    }
    // Unbracketed: runs to the end, or to the next " - " or bracket.
    let c = re!(r"(?i)(?:\s*[-,]\s*|\s+)(?:narrated|read)\s+by\s+(.+?)(\s*$|\s+-\s|\s*[(\[])")
        .captures(name)?;
    let whole = c.get(0).unwrap();
    let rest = format!(
        "{}{}{}",
        &name[..whole.start()],
        &c[2],
        &name[whole.end()..]
    );
    Some((rest.trim().to_string(), tidy(&c[1])))
}

/// Drop audio release noise from a name: `(MP3 64kbps)`, `(Unabridged)`, and trailing
/// `64k`, `128kbps`, `MP3`, `Unabridged`, `Audiobook` tokens. Words inside a title are kept
/// ("The Unabridged Journals").
pub fn strip_audio_noise(name: &str) -> String {
    const TOKEN: &str = r"\d{2,3}\s?k(?:bps)?|mp3|m4b|aac|vbr|cbr|unabridged|abridged|audio[\s._-]?books?|h(?:ö|oe)rbuch";
    static PAREN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)\s*[(\[][^()\[\]]*\b(?:{TOKEN})\b[^()\[\]]*[)\]]"
        ))
        .unwrap()
    });
    static TRAILING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"(?i)(?:^|[\s._,-]+)(?:{TOKEN})$")).unwrap());
    let mut s = PAREN.replace_all(name, "").into_owned();
    while let Some(m) = TRAILING.find(&s) {
        if m.start() == 0 {
            break;
        }
        s.truncate(m.start());
    }
    s.trim().to_string()
}

/// Clean an album tag used as a book title: per-disc albums of CD rips (`Title (Disc 01)`,
/// `Title - CD2`, `Title, Disc 3 of 10`) and `(Unabridged)`. Part markers are kept for
/// [`take_part`].
pub fn clean_album(album: &str) -> String {
    const DISC: &str = r"(?:cd|disc|disk)\s*\d+(?:\s*(?:of|/)\s*\d+)?";
    static BRACKETED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)\s*[(\[]\s*(?:{DISC}|(?:un)?abridged)\s*[)\]]"
        ))
        .unwrap()
    });
    static BARE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"(?i)(?:\s*[-,:]\s*|\s+){DISC}\s*$")).unwrap());
    let s = BRACKETED.replace_all(album, "");
    let s = BARE.replace(&s, "");
    let s = s.trim();
    if s.is_empty() { album.trim() } else { s }.to_string()
}

/// Parse one name (a file stem or folder name).
pub fn parse_name(name: &str) -> BookMeta {
    let mut m = BookMeta {
        asin: find_asin(name),
        isbn: find_isbn(name),
        ..Default::default()
    };
    let unnarrated = split_narrator(name);
    let name = match unnarrated {
        Some((rest, narrator)) => {
            m.narrator = Some(narrator);
            rest
        }
        None => name.to_string(),
    };
    let name = strip_audio_noise(&name);
    let name = name.as_str();
    let unsplit = split_part(name);
    let name = match &unsplit {
        Some((rest, part, parts)) => {
            m.part = Some(part.clone());
            m.parts = parts.clone();
            rest.as_str()
        }
        None => name,
    };
    // Drop bracketed tags: [B08G9PRS1K], [epub], (retail), {z-lib.org}, ...
    let mut s = re!(r"\[[^\]]*\]|\{[^}]*\}|\((?i:retail|epub|mobi|azw3|pdf|unabridged|abridged|z-lib(?:\.org)?|ebook|audiobook|m4b|mp3)\)")
        .replace_all(name, " ")
        .to_string();
    if let Some(isbn) = &m.isbn {
        s = s.replace(isbn.as_str(), " ");
    }
    if let Some(c) = re!(r"\s*\((\d{4})\)\s*$").captures(&s) {
        m.year = Some(c[1].to_string());
        s.truncate(c.get(0).unwrap().start());
    }
    let mut s = strip_audio_noise(&s);
    // "Title (Series #3) - Author"
    if let Some(c) = re!(
        r"(?i)^(.+?)\s*\(([^()]+?),?\s*(?:#|book\s*|vol\.?\s*|volume\s*)(\d+(?:\.\d+)?)\)\s+-\s+(.+)$"
    )
    .captures(s.trim())
    {
        m.title = Some(tidy(&c[1]));
        m.series = Some(tidy(&c[2]));
        m.series_index = Some(c[3].to_string());
        m.author = Some(tidy(&c[4]));
        return m;
    }
    // "Title (Series #3)", "Title (Series, Book 3)"
    if let Some(c) =
        re!(r"(?i)\s*\(([^()]+?),?\s*(?:#|book\s*|vol\.?\s*|volume\s*)(\d+(?:\.\d+)?)\)\s*$")
            .captures(&s)
    {
        m.series = Some(tidy(&c[1]));
        m.series_index = Some(c[2].to_string());
        s.truncate(c.get(0).unwrap().start());
    }
    let s = s.trim().to_string();

    // "Title by Author"
    if !s.contains(" - ")
        && let Some(c) = re!(r"^(.+?)\s+by\s+(.+)$").captures(&s)
    {
        m.title = Some(tidy(&c[1]));
        m.author = Some(tidy(&c[2]));
        return m;
    }
    // "01 - Title", "Book 1 - Title"
    if let Some(c) =
        re!(r"(?i)^(?:book\s*|vol\.?\s*|#)?(\d{1,3}(?:\.\d)?)\s*[-.]\s+(.+)$").captures(&s)
    {
        if m.series_index.is_none() {
            let i = c[1].trim_start_matches('0');
            m.series_index = Some(if i.is_empty() {
                "0".into()
            } else {
                i.to_string()
            });
        }
        m.title = Some(tidy(&c[2]));
        return m;
    }
    let parts: Vec<&str> = s
        .split(" - ")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    match parts.as_slice() {
        [] => {}
        [title] => m.title = Some(tidy(title)),
        [author, title] => {
            m.author = Some(tidy(author));
            m.title = Some(tidy(title));
        }
        [author, middle @ .., title] => {
            m.author = Some(tidy(author));
            m.title = Some(tidy(title));
            let middle = middle.join(" - ");
            if let Some(c) = re!(r"(?i)^(.*?)[\s,]*(?:#|book\s*|vol\.?\s*)?(\d{1,3}(?:\.\d+)?)$")
                .captures(&middle)
            {
                if !c[1].trim().is_empty() {
                    m.series = Some(tidy(&c[1]));
                }
                m.series_index =
                    Some(c[2].trim_start_matches('0').to_string()).filter(|i| !i.is_empty());
            } else {
                m.series = Some(tidy(&middle));
            }
        }
    }
    m
}

/// Parse a book from its path relative to the watch input. `name` is the file stem (for
/// ebooks and single-file audiobooks) or the book folder (multi-file audiobooks). Folders
/// above it fill in the author and series (`Author/Series/01 - Title`).
pub fn parse(rel: &Path, is_dir: bool) -> BookMeta {
    let comps: Vec<&str> = rel.iter().filter_map(|c| c.to_str()).collect();
    let (name, dirs) = match comps.split_last() {
        Some((last, dirs)) => {
            let n = if is_dir {
                *last
            } else {
                Path::new(last)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or(last)
            };
            (n, dirs)
        }
        None => return BookMeta::default(),
    };
    let mut m = parse_name(name);
    // Calibre-style "Author/Title (123)/Title - Author.epub": the folder adds nothing new.
    let dirs: Vec<&str> = dirs
        .iter()
        .copied()
        .filter(|d| !re!(r"(?i)^(cd|disc|disk|part)\s*\d+$").is_match(d))
        .collect();
    match dirs.as_slice() {
        [] => {}
        [.., author, series] if m.author.is_none() => {
            m.author = Some(tidy(author));
            if m.series.is_none() {
                m.series = Some(tidy(series));
            }
        }
        [.., one] if m.author.is_none() => {
            let d = parse_name(one);
            if d.title.is_some() && d.author.is_none() {
                m.author = d.title;
            } else {
                m.fill_from(d);
            }
        }
        _ => {}
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(s: &str) -> BookMeta {
        parse_name(s)
    }

    #[test]
    fn author_title() {
        let m = n("Brandon Sanderson - The Way of Kings");
        assert_eq!(
            (m.author.as_deref(), m.title.as_deref()),
            (Some("Brandon Sanderson"), Some("The Way of Kings"))
        );
        let m = n("Andy Weir - Project Hail Mary (2021) [B08G9PRS1K]");
        assert_eq!(m.year.as_deref(), Some("2021"));
        assert_eq!(m.asin.as_deref(), Some("B08G9PRS1K"));
        assert_eq!(m.title.as_deref(), Some("Project Hail Mary"));
        let m = n("The Hobbit by J.R.R. Tolkien");
        assert_eq!(
            (m.author.as_deref(), m.title.as_deref()),
            (Some("J.R.R. Tolkien"), Some("The Hobbit"))
        );
    }

    #[test]
    fn series_forms() {
        let m = n("Brandon Sanderson - Stormlight Archive 02 - Words of Radiance");
        assert_eq!(m.series.as_deref(), Some("Stormlight Archive"));
        assert_eq!(m.series_index.as_deref(), Some("2"));
        assert_eq!(m.title.as_deref(), Some("Words of Radiance"));
        let m = n("Words of Radiance (The Stormlight Archive #2)");
        assert_eq!(m.series.as_deref(), Some("The Stormlight Archive"));
        assert_eq!(m.series_index.as_deref(), Some("2"));
        assert_eq!(m.title.as_deref(), Some("Words of Radiance"));
        let m = n("Words of Radiance (The Stormlight Archive #2) - Brandon Sanderson");
        assert_eq!(m.author.as_deref(), Some("Brandon Sanderson"));
        assert_eq!(m.title.as_deref(), Some("Words of Radiance"));
        assert_eq!(m.series_index.as_deref(), Some("2"));
        let m = n("Dune (Dune Chronicles, Book 1) (retail)");
        assert_eq!(
            (m.series.as_deref(), m.series_index.as_deref()),
            (Some("Dune Chronicles"), Some("1"))
        );
        let m = n("01 - The Way of Kings");
        assert_eq!(
            (m.series_index.as_deref(), m.title.as_deref()),
            (Some("1"), Some("The Way of Kings"))
        );
    }

    #[test]
    fn folders() {
        let m = parse(
            Path::new("Brandon Sanderson/The Stormlight Archive/01 - The Way of Kings"),
            true,
        );
        assert_eq!(m.author.as_deref(), Some("Brandon Sanderson"));
        assert_eq!(m.series.as_deref(), Some("The Stormlight Archive"));
        assert_eq!(m.series_index.as_deref(), Some("1"));
        assert_eq!(m.title.as_deref(), Some("The Way of Kings"));
        let m = parse(Path::new("Andy Weir/Project Hail Mary.m4b"), false);
        assert_eq!(
            (m.author.as_deref(), m.title.as_deref()),
            (Some("Andy Weir"), Some("Project Hail Mary"))
        );
        let m = parse(Path::new("Frank Herbert - Dune/CD1"), true);
        assert_eq!(
            m.title.as_deref(),
            Some("CD1"),
            "disc folders are not book units by themselves"
        );
    }

    #[test]
    fn parts() {
        let pp = |m: &BookMeta| (m.part.clone(), m.parts.clone());
        let some = |a: &str, b: Option<&str>| (Some(a.to_string()), b.map(str::to_string));

        let m = n("Suzanne Collins - Sunrise on the Reaping (Part 1 of 2)");
        assert_eq!(m.author.as_deref(), Some("Suzanne Collins"));
        assert_eq!(m.title.as_deref(), Some("Sunrise on the Reaping"));
        assert_eq!(pp(&m), some("1", Some("2")));

        let m = n("Suzanne Collins - Sunrise on the Reaping - Part 2 of 2");
        assert_eq!(m.author.as_deref(), Some("Suzanne Collins"));
        assert_eq!(m.title.as_deref(), Some("Sunrise on the Reaping"));
        assert_eq!(pp(&m), some("2", Some("2")));

        let m = n("Sunrise on the Reaping, Part Two by Suzanne Collins");
        assert_eq!(m.title.as_deref(), Some("Sunrise on the Reaping"));
        assert_eq!(m.author.as_deref(), Some("Suzanne Collins"));
        assert_eq!(pp(&m), some("2", None));

        let m = n("Sunrise.on.the.Reaping.Part.1.of.2");
        assert_eq!(m.title.as_deref(), Some("Sunrise on the Reaping"));
        assert_eq!(pp(&m), some("1", Some("2")));

        let m = n("Sunrise on the Reaping [Pt. 1] (The Hunger Games #5) - Suzanne Collins");
        assert_eq!(m.title.as_deref(), Some("Sunrise on the Reaping"));
        assert_eq!(m.series_index.as_deref(), Some("5"));
        assert_eq!(pp(&m), some("1", None));

        let m = n("Suzanne Collins - Sunrise on the Reaping (1 of 2) (2025)");
        assert_eq!(m.title.as_deref(), Some("Sunrise on the Reaping"));
        assert_eq!(m.year.as_deref(), Some("2025"));
        assert_eq!(pp(&m), some("1", Some("2")));

        // Not parts: chapter files, words that merely contain "part", impossible counts.
        assert_eq!(pp(&n("Part 01")), (None, None));
        assert_eq!(n("Part 01").title.as_deref(), Some("Part 01"));
        assert_eq!(pp(&n("Jane Doe - The Departure 2")), (None, None));
        assert_eq!(pp(&n("Jane Doe - Counterpart")), (None, None));
        assert_eq!(pp(&n("Jane Doe - Title (Part 3 of 2)")), (None, None));

        let mut m = BookMeta {
            title: Some("Sunrise on the Reaping (Part 1 of 2)".into()),
            ..Default::default()
        };
        take_part(&mut m);
        assert_eq!(m.title.as_deref(), Some("Sunrise on the Reaping"));
        assert_eq!(pp(&m), some("1", Some("2")));
    }

    #[test]
    fn audio_release_names() {
        let m = n("Andy Weir - Project Hail Mary (Unabridged) [64kbps]");
        assert_eq!(m.author.as_deref(), Some("Andy Weir"));
        assert_eq!(m.title.as_deref(), Some("Project Hail Mary"));

        let m = n("Project Hail Mary by Andy Weir, Narrated by Ray Porter (MP3 128kbps)");
        assert_eq!(m.title.as_deref(), Some("Project Hail Mary"));
        assert_eq!(m.author.as_deref(), Some("Andy Weir"));
        assert_eq!(m.narrator.as_deref(), Some("Ray Porter"));

        let m = n("Andy Weir - Project Hail Mary - Read by Ray Porter (2021)");
        assert_eq!(m.title.as_deref(), Some("Project Hail Mary"));
        assert_eq!(m.narrator.as_deref(), Some("Ray Porter"));
        assert_eq!(m.year.as_deref(), Some("2021"));

        let m = n("Andy Weir - Project Hail Mary (Narrated by Ray Porter) (2021) MP3 Unabridged");
        assert_eq!(m.title.as_deref(), Some("Project Hail Mary"));
        assert_eq!(m.narrator.as_deref(), Some("Ray Porter"));

        let m = n("Andy Weir - Project Hail Mary_Unabridged_64k");
        assert_eq!(m.title.as_deref(), Some("Project Hail Mary"));

        let m = n("Andy Weir - Project Hail Mary (2021) 128kbps");
        assert_eq!(m.title.as_deref(), Some("Project Hail Mary"));
        assert_eq!(m.year.as_deref(), Some("2021"));

        let m = n("Suzanne Collins - Sunrise on the Reaping (Part 1 of 2) (Unabridged) MP3");
        assert_eq!(m.title.as_deref(), Some("Sunrise on the Reaping"));
        assert_eq!(m.part.as_deref(), Some("1"));

        // Words that are part of a title stay.
        let m = n("Sylvia Plath - The Unabridged Journals of Sylvia Plath");
        assert_eq!(
            m.title.as_deref(),
            Some("The Unabridged Journals of Sylvia Plath")
        );
        assert_eq!(n("Audiobook").title.as_deref(), Some("Audiobook"));
    }

    #[test]
    fn album_cleanup() {
        assert_eq!(
            clean_album("Project Hail Mary (Disc 01)"),
            "Project Hail Mary"
        );
        assert_eq!(clean_album("Project Hail Mary - CD2"), "Project Hail Mary");
        assert_eq!(
            clean_album("Project Hail Mary, Disc 3 of 10"),
            "Project Hail Mary"
        );
        assert_eq!(
            clean_album("Project Hail Mary [CD 3/10]"),
            "Project Hail Mary"
        );
        assert_eq!(
            clean_album("Project Hail Mary (Unabridged)"),
            "Project Hail Mary"
        );
        assert_eq!(
            clean_album("Sunrise on the Reaping (Part 1 of 2)"),
            "Sunrise on the Reaping (Part 1 of 2)"
        );
        assert_eq!(clean_album("Disc 1"), "Disc 1");
    }

    #[test]
    fn isbn_in_name() {
        let m = n("9780765326355");
        assert_eq!(m.isbn.as_deref(), Some("9780765326355"));
    }
}
