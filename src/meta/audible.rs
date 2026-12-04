//! Audiobook metadata from the public Audible catalog API (no account or key needed).
//!
//! Lookup order:
//! 1. `/1.0/catalog/products/{asin}`, when the book has an ASIN;
//! 2. `/1.0/catalog/products?title=…&author=…`, then by title alone.

use std::sync::Arc;

use anyhow::Result;
use serde::Deserialize;

use super::{Http, authors_match, encode, name_score, null_default, split_names};
use crate::meta::embedded::BookMeta;
use crate::parse::common::re;
use crate::template::Vars;

const GROUPS: &str = "contributors,series,product_attrs,product_desc";

pub struct Audible {
    http: Arc<Http>,
    base: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct One {
    product: Option<Product>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Many {
    #[serde(deserialize_with = "null_default")]
    products: Vec<Product>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Product {
    asin: Option<String>,
    title: Option<String>,
    subtitle: Option<String>,
    #[serde(deserialize_with = "null_default")]
    authors: Vec<Person>,
    #[serde(deserialize_with = "null_default")]
    narrators: Vec<Person>,
    #[serde(deserialize_with = "null_default")]
    series: Vec<SeriesRef>,
    release_date: Option<String>,
    issue_date: Option<String>,
    format_type: Option<String>,
    content_delivery_type: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Person {
    #[serde(deserialize_with = "null_default")]
    name: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct SeriesRef {
    #[serde(deserialize_with = "null_default")]
    title: String,
    sequence: Option<String>,
}

/// The API host of an Audible marketplace (`us`, `uk`, `de`, ...). `None` for an empty or
/// unknown region.
fn host(region: &str) -> Option<&'static str> {
    Some(match region.trim().to_ascii_lowercase().as_str() {
        "us" | "com" => "api.audible.com",
        "uk" | "gb" | "co.uk" => "api.audible.co.uk",
        "de" => "api.audible.de",
        "fr" => "api.audible.fr",
        "ca" => "api.audible.ca",
        "au" | "com.au" => "api.audible.com.au",
        "it" => "api.audible.it",
        "es" => "api.audible.es",
        "in" => "api.audible.in",
        "jp" | "co.jp" => "api.audible.co.jp",
        _ => return None,
    })
}

impl Audible {
    /// `None` when `region` is empty (disabled) or unknown (logged). A URL instead of a
    /// region names the API host directly (a proxy, or a test server).
    pub fn new(http: Arc<Http>, region: &str) -> Option<Self> {
        let region = region.trim();
        if region.is_empty() {
            return None;
        }
        if region.starts_with("http://") || region.starts_with("https://") {
            return Some(Self {
                http,
                base: format!("{}/1.0/catalog/products", region.trim_end_matches('/')),
            });
        }
        let Some(h) = host(region) else {
            tracing::warn!("unknown audible_region {region:?}: Audible lookups are off");
            return None;
        };
        Some(Self {
            http,
            base: format!("https://{h}/1.0/catalog/products"),
        })
    }

    fn get<T: serde::de::DeserializeOwned + Default>(&self, query: &str) -> Result<T> {
        let url = format!("{}{query}", self.base);
        let key = format!("audible:{url}");
        match self
            .http
            .get_json_opt(&url, &key, &[("Accept", "application/json")])?
        {
            Some(v) => Ok(serde_json::from_value(v)?),
            None => Ok(T::default()),
        }
    }

    fn by_asin(&self, asin: &str) -> Result<Option<BookMeta>> {
        let one: One = self.get(&format!("/{}?response_groups={GROUPS}", encode(asin)))?;
        Ok(one.product.filter(|p| p.title.is_some()).map(to_meta))
    }

    fn search(&self, title: &str, author: Option<&str>) -> Result<Option<BookMeta>> {
        let first = author.and_then(|a| split_names(a).into_iter().next());
        let mut queries = vec![first.as_deref()];
        if first.is_some() {
            // The author tag may be wrong or spelled differently: try the title alone too.
            queries.push(None);
        }
        for a in queries {
            let mut q = format!(
                "?num_results=10&products_sort_by=Relevance&response_groups={GROUPS}&title={}",
                encode(title)
            );
            if let Some(a) = a {
                q.push_str(&format!("&author={}", encode(a)));
            }
            let many: Many = self.get(&q)?;
            if let Some(p) = best(many.products, title, author) {
                return Ok(Some(to_meta(p)));
            }
        }
        Ok(None)
    }

    /// Replace the book variables with Audible's metadata when a match is found.
    pub fn enrich(&self, vars: &mut Vars) -> Result<bool> {
        let have = BookMeta::from_vars(vars);
        let mut found = None;
        if let Some(asin) = &have.asin {
            found = self.by_asin(asin)?;
        }
        if found.is_none()
            && let Some(title) = &have.title
        {
            found = self.search(title, have.author.as_deref())?;
        }
        let Some(mut meta) = found else {
            return Ok(false);
        };
        meta.fill_from(have);
        meta.into_vars(vars);
        Ok(true)
    }
}

/// The best-matching product: exact titles before partial ones, unabridged before abridged,
/// then Audible's own order. Podcasts and products by other authors are skipped.
fn best(products: Vec<Product>, title: &str, author: Option<&str>) -> Option<Product> {
    let want = strip_noise(title);
    products
        .into_iter()
        .enumerate()
        .filter(|(_, p)| {
            !p.content_delivery_type
                .as_deref()
                .is_some_and(|t| t.starts_with("Podcast"))
        })
        .filter_map(|(i, p)| {
            let t = p.title.as_deref()?;
            let full = match &p.subtitle {
                Some(s) => format!("{t}: {s}"),
                None => t.to_string(),
            };
            let score = name_score(title, &[t, &full]).max(name_score(&want, &[&strip_noise(t)]));
            if score == 0 {
                return None;
            }
            let names: Vec<&str> = p.authors.iter().map(|a| a.name.as_str()).collect();
            if author.is_some_and(|a| !authors_match(a, &names)) {
                return None;
            }
            let unabridged = !p
                .format_type
                .as_deref()
                .is_some_and(|f| f.eq_ignore_ascii_case("abridged"));
            Some(((score, unabridged, std::cmp::Reverse(i)), p))
        })
        .max_by_key(|(k, _)| *k)
        .map(|(_, p)| p)
}

/// "Oathbringer (Unabridged)", "Oathbringer: Book Three of the Stormlight Archive" and
/// "Oathbringer (The Stormlight Archive, Book 3)" all become "Oathbringer".
fn strip_noise(t: &str) -> String {
    let t = re!(r"(?i)\s*[(\[][^()\[\]]*\b(?:unabridged|abridged|book|#|series|volume|vol\.?)\b[^()\[\]]*[)\]]")
        .replace_all(t, "");
    let t = re!(r"(?i)\s*:\s*(?:book|volume|part)\b.*$").replace(&t, "");
    t.trim().to_string()
}

fn to_meta(p: Product) -> BookMeta {
    let join = |v: &[Person]| {
        let names: Vec<&str> = v
            .iter()
            .map(|x| x.name.trim())
            .filter(|n| !n.is_empty())
            .collect();
        (!names.is_empty()).then(|| names.join(", "))
    };
    let series = p.series.iter().find(|s| !s.title.trim().is_empty());
    BookMeta {
        title: p
            .title
            .as_deref()
            .map(strip_noise)
            .filter(|t| !t.is_empty()),
        author: p
            .authors
            .iter()
            .map(|a| a.name.trim())
            .find(|n| !n.is_empty())
            .map(str::to_string),
        narrator: join(&p.narrators),
        series: series.map(|s| s.title.trim().to_string()),
        series_index: series
            .and_then(|s| s.sequence.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        year: p
            .release_date
            .as_deref()
            .or(p.issue_date.as_deref())
            .and_then(|d| d.get(..4))
            .filter(|y| y.chars().all(|c| c.is_ascii_digit()))
            .map(str::to_string),
        asin: p.asin.filter(|a| !a.is_empty()),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str = r#"{"products":[
        {"asin":"B0000PODC1","title":"Oathbringer Talk","authors":[{"name":"Brandon Sanderson"}],"content_delivery_type":"PodcastParent"},
        {"asin":"B0000ABRG1","title":"Oathbringer","format_type":"abridged","authors":[{"name":"Brandon Sanderson"}],"narrators":null,"series":null},
        {"asin":"B076PQ2YBK","title":"Oathbringer","subtitle":"The Stormlight Archive, Book 3","format_type":"unabridged",
         "authors":[{"asin":"B001IGFHW6","name":"Brandon Sanderson"}],
         "narrators":[{"name":"Michael Kramer"},{"name":"Kate Reading"}],
         "series":[{"asin":"B010XRUL6Y","sequence":"3","title":"The Stormlight Archive"}],
         "release_date":"2017-11-14","content_delivery_type":"MultiPartBook"},
        {"asin":"B0000OTHR1","title":"Oathbringer","authors":[{"name":"Someone Else"}]}
    ]}"#;

    #[test]
    fn picks_the_unabridged_book() {
        let many: Many = serde_json::from_str(SEARCH).unwrap();
        let p = best(
            many.products,
            "Oathbringer",
            Some("Brandon Sanderson, Michael Kramer"),
        )
        .unwrap();
        let m = to_meta(p);
        assert_eq!(m.asin.as_deref(), Some("B076PQ2YBK"));
        assert_eq!(m.title.as_deref(), Some("Oathbringer"));
        assert_eq!(m.author.as_deref(), Some("Brandon Sanderson"));
        assert_eq!(m.narrator.as_deref(), Some("Michael Kramer, Kate Reading"));
        assert_eq!(m.series.as_deref(), Some("The Stormlight Archive"));
        assert_eq!(m.series_index.as_deref(), Some("3"));
        assert_eq!(m.year.as_deref(), Some("2017"));
    }

    #[test]
    fn no_match_and_nulls() {
        let many: Many = serde_json::from_str(SEARCH).unwrap();
        assert!(best(many.products, "Edgedancer", None).is_none());
        let many: Many = serde_json::from_str(r#"{"products":null}"#).unwrap();
        assert!(many.products.is_empty());
        let one: One = serde_json::from_str(
            r#"{"product":{"asin":"B1","title":"X (Unabridged)","authors":null}}"#,
        )
        .unwrap();
        assert_eq!(to_meta(one.product.unwrap()).title.as_deref(), Some("X"));
    }

    #[test]
    fn titles_and_regions() {
        assert_eq!(strip_noise("Oathbringer (Unabridged)"), "Oathbringer");
        assert_eq!(
            strip_noise("Oathbringer: Book Three of the Stormlight Archive"),
            "Oathbringer"
        );
        assert_eq!(strip_noise("Dune (Dune Chronicles, Book 1)"), "Dune");
        assert_eq!(strip_noise("Project Hail Mary"), "Project Hail Mary");
        assert_eq!(host("UK"), Some("api.audible.co.uk"));
        assert_eq!(host("xx"), None);
    }
}
