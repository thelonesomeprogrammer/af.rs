//! Book and audiobook names: `Author - Title`, `Author - Series 03 - Title`,
//! `Title (Series #3)`, `Title by Author`, and `Author/Series/01 - Title/` folder layouts.

use std::path::Path;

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

/// Parse one name (a file stem or folder name).
pub fn parse_name(name: &str) -> BookMeta {
    let mut m = BookMeta {
        asin: find_asin(name),
        isbn: find_isbn(name),
        ..Default::default()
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
    fn isbn_in_name() {
        let m = n("9780765326355");
        assert_eq!(m.isbn.as_deref(), Some("9780765326355"));
    }
}
