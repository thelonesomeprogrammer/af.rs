//! Movie names: title, year, and multi-part markers.

use std::path::Path;

use super::common::{clean_title, first_tag_pos, part, re};
use crate::template::Vars;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MovieInfo {
    pub title: String,
    pub year: Option<u16>,
    pub part: Option<u32>,
}

impl MovieInfo {
    pub fn into_vars(self, v: &mut Vars) {
        v.insert("title".into(), self.title);
        if let Some(y) = self.year {
            v.insert("year".into(), y.to_string());
        }
        if let Some(p) = self.part {
            v.insert("part".into(), p.to_string());
        }
    }
}

fn is_sep(c: Option<char>) -> bool {
    c.is_none_or(|c| matches!(c, ' ' | '.' | '-' | '_' | '(' | ')' | '[' | ']'))
}

/// Byte offset and value of the release year: the last standalone 19xx/20xx that is not at
/// the very start. "2012 (2009)" gives 2009, and "1917.2019.1080p" gives 2019.
fn find_year(s: &str) -> Option<(usize, u16)> {
    re!(r"(?:19|20)\d{2}")
        .find_iter(s)
        .filter(|m| m.start() > 0)
        .filter(|m| {
            is_sep(s[..m.start()].chars().next_back()) && is_sep(s[m.end()..].chars().next())
        })
        .last()
        .and_then(|m| Some((m.start(), m.as_str().parse().ok()?)))
}

fn parse_name(s: &str) -> Option<MovieInfo> {
    let (cut, year) = match find_year(s) {
        Some((pos, y)) => (pos, Some(y)),
        None => (first_tag_pos(s).unwrap_or(s.len()), None),
    };
    let mut head = &s[..cut];
    if let Some((p, _)) = part(head) {
        head = &head[..p];
    }
    let title = clean_title(head);
    if title.is_empty() {
        return None;
    }
    Some(MovieInfo {
        title,
        year,
        part: part(s).map(|p| p.1),
    })
}

/// Parse a movie from a path relative to the watch input. When the file name has no year but
/// its folder does (`Movie.2010.1080p.BluRay/abc-xyz.mkv`), the folder name is used.
pub fn parse(rel: &Path) -> Option<MovieInfo> {
    let stem = rel.file_stem()?.to_str()?;
    let from_file = parse_name(stem);
    if from_file.as_ref().is_some_and(|m| m.year.is_some()) {
        return from_file;
    }
    let from_dir = rel
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|d| d.to_str())
        .and_then(parse_name);
    match from_dir {
        Some(mut d) if d.year.is_some() => {
            d.part = from_file.and_then(|f| f.part).or(d.part);
            Some(d)
        }
        _ => from_file,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> MovieInfo {
        parse(Path::new(s)).unwrap_or_else(|| panic!("no parse: {s}"))
    }

    #[test]
    fn basic() {
        let m = p("The.Matrix.1999.1080p.BluRay.x264-GRP.mkv");
        assert_eq!((m.title.as_str(), m.year), ("The Matrix", Some(1999)));
        let m = p("Blade Runner 2049 (2017).mkv");
        assert_eq!(
            (m.title.as_str(), m.year),
            ("Blade Runner 2049", Some(2017))
        );
        let m = p("2012.2009.720p.mkv");
        assert_eq!((m.title.as_str(), m.year), ("2012", Some(2009)));
        let m = p("1917.2019.2160p.mkv");
        assert_eq!((m.title.as_str(), m.year), ("1917", Some(2019)));
    }

    #[test]
    fn no_year() {
        let m = p("Some.Movie.1080p.WEB-DL.mkv");
        assert_eq!((m.title.as_str(), m.year), ("Some Movie", None));
    }

    #[test]
    fn folder_fallback_and_parts() {
        let m = p("Inception.2010.1080p.BluRay.x264-GRP/grp-inception-cd2.mkv");
        assert_eq!(
            (m.title.as_str(), m.year, m.part),
            ("Inception", Some(2010), Some(2))
        );
        let m = p("Kill Bill (2003) - Part 1.mkv");
        assert_eq!(
            (m.title.as_str(), m.year, m.part),
            ("Kill Bill", Some(2003), Some(1))
        );
    }
}
