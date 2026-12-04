//! Book metadata from a [rreading-glasses](https://github.com/blampe/rreading-glasses) server
//! (default: the public `https://api.bookinfo.pro`).
//!
//! Lookup order:
//! 1. `/book/isbn/{isbn}`, which redirects to `/book/{id}` and then `/author/{id}?edition={id}`
//! 2. `/book/asin/{asin}`, with the same redirect chain
//! 3. `/search?q=title author`, then `/work/{id}`

use std::sync::Arc;

use anyhow::Result;
use serde::Deserialize;

use super::{Http, authors_match, encode, name_score, null_default, split_names};
use crate::meta::embedded::BookMeta;
use crate::parse::common::re;
use crate::template::Vars;

pub struct ReadingGlasses {
    http: Arc<Http>,
    base: String,
}

#[derive(Debug, Deserialize)]
struct SearchHit {
    #[serde(rename = "workId", alias = "WorkId", default)]
    work_id: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Author {
    #[serde(deserialize_with = "null_default")]
    name: String,
    #[serde(deserialize_with = "null_default")]
    works: Vec<Work>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Work {
    #[serde(deserialize_with = "null_default")]
    foreign_id: u64,
    #[serde(deserialize_with = "null_default")]
    title: String,
    short_title: Option<String>,
    #[serde(deserialize_with = "null_default")]
    authors: Vec<Author>,
    #[serde(deserialize_with = "null_default")]
    series: Vec<Series>,
    release_date: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Series {
    #[serde(deserialize_with = "null_default")]
    title: String,
    #[serde(deserialize_with = "null_default")]
    link_items: Vec<SeriesLink>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct SeriesLink {
    #[serde(deserialize_with = "null_default")]
    foreign_work_id: u64,
    position_in_series: Option<String>,
    series_position: Option<i64>,
    #[serde(deserialize_with = "null_default")]
    primary: bool,
}

impl ReadingGlasses {
    pub fn new(http: Arc<Http>, base: &str) -> Self {
        Self {
            http,
            base: base.trim_end_matches('/').to_string(),
        }
    }

    /// GET and parse; `None` when the server has nothing there (404).
    fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        let url = format!("{}{path}", self.base);
        let key = format!("books:{url}");
        match self
            .http
            .get_json_opt(&url, &key, &[("Accept", "application/json")])?
        {
            Some(v) => Ok(Some(serde_json::from_value(v)?)),
            None => Ok(None),
        }
    }

    fn by_edition(&self, path: &str) -> Result<Option<BookMeta>> {
        let Some(a) = self.get::<Author>(path)? else {
            return Ok(None);
        };
        Ok(a.works.into_iter().next().map(|w| to_meta(w, Some(a.name))))
    }

    fn search(&self, title: &str, author: Option<&str>) -> Result<Option<BookMeta>> {
        // Only the first name of an "Author, Narrator" tag goes into the query.
        let first = author.and_then(|a| split_names(a).into_iter().next());
        let q = match &first {
            Some(a) => format!("{title} {a}"),
            None => title.to_string(),
        };
        let hits: Option<Vec<SearchHit>> = self.get(&format!("/search?q={}", encode(&q)))?;
        for id in hits
            .unwrap_or_default()
            .iter()
            .filter_map(|h| h.work_id)
            .take(5)
        {
            let Some(w) = self.get::<Work>(&format!("/work/{id}"))? else {
                continue;
            };
            if !work_matches(&w, title, author) {
                continue;
            }
            return Ok(Some(to_meta(w, None)));
        }
        Ok(None)
    }

    /// Replace the book variables with canonical metadata when a match is found.
    pub fn enrich(&self, vars: &mut Vars) -> Result<bool> {
        let have = BookMeta::from_vars(vars);
        let mut found = None;
        if let Some(isbn) = &have.isbn {
            found = self.by_edition(&format!("/book/isbn/{isbn}"))?;
        }
        if found.is_none()
            && let Some(asin) = &have.asin
        {
            found = self.by_edition(&format!("/book/asin/{asin}"))?;
        }
        if found.is_none()
            && let Some(title) = &have.title
        {
            found = self.search(title, have.author.as_deref())?;
        }
        let Some(mut meta) = found else {
            return Ok(false);
        };
        // Keep what the lookup does not know (narrator, language, ids).
        meta.fill_from(have);
        meta.into_vars(vars);
        Ok(true)
    }
}

fn work_matches(w: &Work, title: &str, author: Option<&str>) -> bool {
    let titles = [
        w.title.as_str(),
        w.short_title.as_deref().unwrap_or_default(),
    ];
    if name_score(title, &titles) == 0
        && name_score(&strip_series(title), &[&strip_series(&w.title)]) == 0
    {
        return false;
    }
    let names: Vec<&str> = w.authors.iter().map(|a| a.name.as_str()).collect();
    author.is_none_or(|a| authors_match(a, &names))
}

/// "The Way of Kings (The Stormlight Archive, #1)" becomes "The Way of Kings".
fn strip_series(t: &str) -> String {
    re!(r"\s*\([^()]*#\s*\d+(?:\.\d+)?\)\s*$")
        .replace(t, "")
        .trim()
        .to_string()
}

fn to_meta(w: Work, author: Option<String>) -> BookMeta {
    let author = author
        .filter(|a| !a.is_empty())
        .or_else(|| w.authors.first().map(|a| a.name.clone()));
    let link = w
        .series
        .iter()
        .flat_map(|s| s.link_items.iter().map(move |l| (s, l)))
        .filter(|(_, l)| l.foreign_work_id == w.foreign_id || l.foreign_work_id == 0)
        .max_by_key(|(_, l)| l.primary);
    let (series, series_index) = match link {
        Some((s, l)) => (
            Some(s.title.clone()).filter(|t| !t.is_empty()),
            l.position_in_series
                .clone()
                .filter(|p| !p.is_empty())
                .or(l.series_position.map(|p| p.to_string())),
        ),
        None => (None, None),
    };
    BookMeta {
        title: Some(strip_series(&w.title)).filter(|t| !t.is_empty()),
        author,
        series,
        series_index,
        year: w
            .release_date
            .as_deref()
            .and_then(|d| d.get(..4))
            .filter(|y| y.chars().all(|c| c.is_ascii_digit()))
            .map(str::to_string),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nulls_are_empty() {
        let a: Author = serde_json::from_str(
            r#"{"Name":"Brandon Sanderson","Works":[{"ForeignId":1,"Title":"Oathbringer (The Stormlight Archive, #3)","Authors":null,"Series":[{"Title":"The Stormlight Archive","LinkItems":null}],"ReleaseDate":"2017-11-14"}]}"#,
        )
        .unwrap();
        let m = to_meta(a.works.into_iter().next().unwrap(), Some(a.name));
        assert_eq!(m.title.as_deref(), Some("Oathbringer"));
        assert_eq!(m.author.as_deref(), Some("Brandon Sanderson"));
        assert_eq!(m.year.as_deref(), Some("2017"));
        let a: Author = serde_json::from_str(r#"{"Name":null,"Works":null}"#).unwrap();
        assert!(a.works.is_empty());
        let hits: Option<Vec<SearchHit>> = serde_json::from_str("null").unwrap();
        assert!(hits.is_none());
    }

    #[test]
    fn narrator_in_author_tag() {
        let w: Work = serde_json::from_str(
            r#"{"ForeignId":1,"Title":"Oathbringer","Authors":[{"Name":"Brandon Sanderson"}]}"#,
        )
        .unwrap();
        assert!(work_matches(
            &w,
            "Oathbringer",
            Some("Brandon Sanderson, Michael Kramer, Kate Reading")
        ));
        assert!(work_matches(
            &w,
            "Oathbringer",
            Some("Michael Kramer; Brandon Sanderson")
        ));
        assert!(!work_matches(&w, "Oathbringer", Some("Someone Else")));
        assert!(!work_matches(&w, "Edgedancer", Some("Brandon Sanderson")));
    }
}
