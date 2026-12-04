//! Online metadata: an HTTP client with a persistent cache (the `http_cache` table of the
//! database), plus the providers
//! (TMDB for video, rreading-glasses for books).

pub mod audible;
pub mod embedded;
pub mod readinglasses;
pub mod tmdb;

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{Config, Kind};
use crate::store::{self, Store};
use crate::template::Vars;

/// Blocking HTTP GET for JSON, with a persistent cache keyed by URL (secrets excluded).
pub struct Http {
    agent: ureq::Agent,
    store: Option<Arc<Store>>,
    ttl: Duration,
    /// `None`: the server answered 404.
    memo: Mutex<HashMap<String, Option<Value>>>,
}

#[derive(Serialize, Deserialize)]
struct CacheEntry {
    /// Unix seconds when fetched.
    t: u64,
    key: String,
    body: Value,
    /// The server answered 404 (remembered, so a missing ISBN/ASIN is not asked again).
    #[serde(default)]
    missing: bool,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Import the `*.json` files of a legacy cache folder into the store (one-time).
pub(crate) fn import_legacy_cache(store: &Store, dir: &Path) -> Result<usize> {
    let mut n = 0;
    let mut ops = Vec::new();
    for e in fs::read_dir(dir)?.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&p)
            && let Ok(entry) = serde_json::from_str::<CacheEntry>(&text)
        {
            ops.push(store::Op::put(store::HTTP_CACHE, &entry.key, 0, &entry)?);
            n += 1;
            if ops.len() >= 256 {
                store.write(std::mem::take(&mut ops))?;
            }
        }
    }
    store.write(ops)?;
    Ok(n)
}

/// Percent-encode a query value (RFC 3986 unreserved characters are kept).
pub fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl Http {
    pub fn new(timeout: Duration, store: Option<Arc<Store>>, ttl: Duration) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            // Statuses are handled in `get_json`, so 429/503 can be retried.
            .http_status_as_error(false)
            .user_agent(concat!(
                "afrs/",
                env!("CARGO_PKG_VERSION"),
                " (+https://github.com/thelonesomeprogrammer/af.rs)"
            ))
            .build();
        Self {
            agent: config.into(),
            store,
            ttl,
            memo: Mutex::new(HashMap::new()),
        }
    }

    /// GET `url` (which may contain secrets) and parse JSON. `key` identifies the request for
    /// caching and logs and must not contain secrets. A 404 is an error.
    pub fn get_json(&self, url: &str, key: &str, headers: &[(&str, &str)]) -> Result<Value> {
        self.get_json_opt(url, key, headers)?
            .with_context(|| format!("request failed: {key}: http status: 404"))
    }

    /// Like [`Http::get_json`], but a 404 (nothing at that URL) is `Ok(None)`.
    pub fn get_json_opt(
        &self,
        url: &str,
        key: &str,
        headers: &[(&str, &str)],
    ) -> Result<Option<Value>> {
        if let Some(v) = self.memo.lock().unwrap().get(key) {
            return Ok(v.clone());
        }
        if let Some(db) = &self.store {
            match db.get::<CacheEntry>(store::HTTP_CACHE, key) {
                Ok(Some(e)) if e.key == key && now().saturating_sub(e.t) < self.ttl.as_secs() => {
                    tracing::trace!("cache hit {key}");
                    let body = (!e.missing).then_some(e.body);
                    self.memo.lock().unwrap().insert(key.into(), body.clone());
                    return Ok(body);
                }
                Ok(_) => {}
                Err(e) => tracing::warn!("cannot read metadata cache: {e:#}"),
            }
        }

        let body = self.fetch(url, key, headers)?;

        if let Some(db) = &self.store {
            let entry = CacheEntry {
                t: now(),
                key: key.into(),
                missing: body.is_none(),
                body: body.clone().unwrap_or(Value::Null),
            };
            if let Err(e) = db.put(store::HTTP_CACHE, key, 0, &entry) {
                tracing::warn!("cannot write metadata cache: {e:#}");
            }
        }
        self.memo.lock().unwrap().insert(key.into(), body.clone());
        Ok(body)
    }

    /// Drop cache entries older than the TTL.
    pub fn expire(&self) {
        if let Some(db) = &self.store
            && let Err(e) = db.expire(store::HTTP_CACHE, now().saturating_sub(self.ttl.as_secs()))
        {
            tracing::warn!("cannot expire metadata cache: {e:#}");
        }
    }

    /// GET with retries: rate limits (429) and temporary outages (502/503/504) are retried
    /// with backoff, honouring `Retry-After` when the server sends it.
    /// A 404 is `Ok(None)`.
    fn fetch(&self, url: &str, key: &str, headers: &[(&str, &str)]) -> Result<Option<Value>> {
        let mut attempt = 0;
        loop {
            tracing::debug!("GET {key}");
            let mut req = self.agent.get(url);
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            let mut resp = req
                .call()
                .with_context(|| format!("request failed: {key}"))?;
            let status = resp.status().as_u16();
            if (200..300).contains(&status) {
                return resp
                    .body_mut()
                    .read_json()
                    .map(Some)
                    .with_context(|| format!("invalid JSON from {key}"));
            }
            if status == 404 {
                tracing::debug!("{key}: not found");
                return Ok(None);
            }
            if !matches!(status, 429 | 502 | 503 | 504) || attempt >= MAX_RETRIES {
                anyhow::bail!("request failed: {key}: http status: {status}");
            }
            let wait = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .map(Duration::from_secs)
                .unwrap_or(Duration::from_secs(1 << attempt))
                .min(MAX_RETRY_WAIT);
            attempt += 1;
            tracing::info!(
                "{key}: http status {status}, retry {attempt}/{MAX_RETRIES} in {}s",
                wait.as_secs()
            );
            std::thread::sleep(wait);
        }
    }
}

/// Retries after a rate limit or temporary server error (backoff 1s, 2s, 4s, ...).
const MAX_RETRIES: u32 = 4;
/// Upper bound for one wait, also for a long `Retry-After`.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(60);

/// Deserialize a field that the server may send as `null`: `null` becomes the default.
/// (`#[serde(default)]` alone only covers a missing field.)
pub(crate) fn null_default<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// The names in an author field: tags often hold `Author, Narrator`, `A; B` or `A & B`.
pub fn split_names(s: &str) -> Vec<String> {
    crate::parse::common::re!(r"(?i)\s*(?:[,;/&]|\band\b)\s*")
        .split(s)
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect()
}

/// Does any name of the author field `want` match one of the candidate's authors?
/// True when either side has no names.
pub fn authors_match(want: &str, got: &[&str]) -> bool {
    let want = split_names(want);
    want.is_empty()
        || got.is_empty()
        || want
            .iter()
            .any(|w| name_score(w, got) > 0 || name_score(w, &[&got.join(" ")]) > 0)
}

/// All configured metadata providers.
#[derive(Default)]
pub struct Metadata {
    pub tmdb: Option<tmdb::Tmdb>,
    pub books: Option<readinglasses::ReadingGlasses>,
    /// Audible catalog, for audiobooks.
    pub audible: Option<audible::Audible>,
}

impl Metadata {
    pub fn from_config(cfg: &Config, store: Option<Arc<Store>>) -> Self {
        let m = &cfg.metadata;
        let http = Arc::new(Http::new(
            Duration::from_secs(m.timeout_secs.max(1)),
            store,
            Duration::from_secs(m.cache_ttl_hours * 3600),
        ));
        http.expire();
        let tmdb = m
            .tmdb_api_key
            .as_deref()
            .map(|key| tmdb::Tmdb::new(http.clone(), &m.tmdb_url, key, &m.language));
        let books = Some(m.books_url.trim())
            .filter(|u| !u.is_empty())
            .map(|u| readinglasses::ReadingGlasses::new(http.clone(), u));
        let audible = audible::Audible::new(http.clone(), &m.audible_region);
        Self {
            tmdb,
            books,
            audible,
        }
    }

    /// Improve `vars` with online metadata. On failure the offline values are kept.
    pub fn enrich(&self, kind: Kind, vars: &mut Vars) -> Lookup {
        let result = match (kind, &self.tmdb) {
            (Kind::Tv, Some(t)) => t.enrich_tv(vars),
            (Kind::Movie, Some(t)) => t.enrich_movie(vars),
            (Kind::Audiobook, _) => {
                // Audible knows audiobooks best (narrator, series, ASIN); the book server is
                // the fallback. A failure of one is only reported if the other found nothing.
                let mut failed = None;
                if let Some(a) = &self.audible {
                    match a.enrich(vars) {
                        Ok(true) => return Lookup::Matched,
                        Ok(false) => {}
                        Err(e) => {
                            tracing::info!("audible lookup failed: {e:#}");
                            failed = Some(e);
                        }
                    }
                }
                if let Some(b) = &self.books {
                    match (b.enrich(vars), failed) {
                        (Ok(false), Some(e)) => Err(e),
                        (r, _) => r,
                    }
                } else if self.audible.is_none() {
                    return Lookup::NoProvider;
                } else {
                    failed.map_or(Ok(false), Err)
                }
            }
            (Kind::Ebook, _) => match &self.books {
                Some(b) => b.enrich(vars),
                None => return Lookup::NoProvider,
            },
            _ => return Lookup::NoProvider,
        };
        match result {
            Ok(true) => Lookup::Matched,
            Ok(false) => {
                tracing::info!(
                    "no {kind} metadata match for {:?}",
                    vars.get("show").or(vars.get("title"))
                );
                Lookup::NoMatch
            }
            Err(e) => {
                tracing::warn!("{kind} metadata lookup failed: {e:#}");
                Lookup::Failed(format!("{e:#}"))
            }
        }
    }
}

/// Outcome of [`Metadata::enrich`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Matched,
    /// The provider answered, but nothing matched clearly.
    NoMatch,
    /// The lookup failed (network, rate limit, bad response).
    Failed(String),
    /// No provider is configured for this kind.
    NoProvider,
}

/// Lowercase alphanumerics only, with `&` read as `and`: for fuzzy title comparison.
pub fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.replace('&', "and").chars().flat_map(char::to_lowercase) {
        match fold(c) {
            Some(f) => out.push_str(f),
            None if c.is_alphanumeric() => out.push(c),
            None => {}
        }
    }
    out
}

/// ASCII folding of common Latin diacritics, so "Léon" matches "Leon".
fn fold(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' => "a",
        'ç' | 'č' | 'ć' => "c",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' => "e",
        'ì' | 'í' | 'î' | 'ï' | 'ī' => "i",
        'ñ' | 'ń' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' => "o",
        'ù' | 'ú' | 'û' | 'ü' | 'ū' => "u",
        'ý' | 'ÿ' => "y",
        'š' | 'ś' => "s",
        'ž' | 'ź' | 'ż' => "z",
        'ł' => "l",
        'ß' => "ss",
        'æ' => "ae",
        'œ' => "oe",
        _ => return None,
    })
}

/// How well a candidate's names match the parsed query: 3 exact, 1 containment, 0 no match.
pub fn name_score(query: &str, names: &[&str]) -> i32 {
    let q = norm(query);
    if q.is_empty() {
        return 0;
    }
    names
        .iter()
        .map(|n| {
            let n = norm(n);
            if n == q {
                3
            } else if !n.is_empty()
                && n.len().min(q.len()) >= 4
                && (n.contains(&q) || q.contains(&n))
            {
                1
            } else {
                0
            }
        })
        .max()
        .unwrap_or(0)
}

/// Year agreement: +2 same, +1 off by one, -2 further apart, 0 if either is unknown.
pub fn year_score(want: Option<u16>, got: Option<u16>) -> i32 {
    match (want, got) {
        (Some(a), Some(b)) if a == b => 2,
        (Some(a), Some(b)) if a.abs_diff(b) == 1 => 1,
        (Some(_), Some(_)) => -2,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoring() {
        assert_eq!(name_score("The Office US", &["The Office"]), 1);
        assert_eq!(
            name_score(
                "Marvels Agents of S.H.I.E.L.D.",
                &["Marvel's Agents of S.H.I.E.L.D."]
            ),
            3
        );
        assert_eq!(name_score("Law and Order SVU", &["Law & Order: SVU"]), 3);
        assert_eq!(name_score("Up", &["Upgrade"]), 0);
        assert_eq!(
            name_score("Leon The Professional", &["Léon: The Professional"]),
            3
        );
        assert_eq!(name_score("Lost", &["Something Else"]), 0);
        assert_eq!(year_score(Some(2005), Some(2005)), 2);
        assert_eq!(year_score(Some(2005), Some(1990)), -2);
        assert_eq!(year_score(None, Some(1990)), 0);
    }

    #[test]
    fn encoding() {
        assert_eq!(encode("Law & Order: SVU"), "Law%20%26%20Order%3A%20SVU");
        assert_eq!(encode("Amélie"), "Am%C3%A9lie");
    }
}
