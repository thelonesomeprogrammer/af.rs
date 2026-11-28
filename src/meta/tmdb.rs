//! The Movie Database (TMDB) v3 API: canonical show/movie names, years and episode titles.

use std::sync::Arc;

use anyhow::Result;
use serde::Deserialize;

use super::{Http, encode, name_score, year_score};
use crate::template::Vars;

pub struct Tmdb {
    http: Arc<Http>,
    base: String,
    /// v3 API key (query parameter) or v4 read access token (bearer header).
    key: String,
    bearer: bool,
    language: String,
}

#[derive(Debug, Deserialize)]
struct Page<T> {
    #[serde(default = "Vec::new")]
    results: Vec<T>,
}

#[derive(Debug, Deserialize)]
struct TvResult {
    id: u64,
    name: String,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MovieResult {
    id: u64,
    title: String,
    #[serde(default)]
    original_title: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Season {
    #[serde(default)]
    episodes: Vec<Episode>,
}

#[derive(Debug, Deserialize)]
struct Episode {
    episode_number: u32,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    air_date: Option<String>,
}

fn year_of(date: &Option<String>) -> Option<u16> {
    date.as_deref()
        .and_then(|d| d.get(..4))
        .and_then(|y| y.parse().ok())
}

impl Tmdb {
    pub fn new(http: Arc<Http>, base: &str, key: &str, language: &str) -> Self {
        let key = key.trim().to_string();
        // v4 tokens are JWTs; v3 keys are 32 hex characters.
        let bearer = key.starts_with("eyJ") && key.len() > 40;
        Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            key,
            bearer,
            language: language.into(),
        }
    }

    fn get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<T> {
        let mut query: Vec<(&str, String)> = params.to_vec();
        query.push(("language", self.language.clone()));
        let qs = |q: &[(&str, String)]| {
            q.iter()
                .map(|(k, v)| format!("{k}={}", encode(v)))
                .collect::<Vec<_>>()
                .join("&")
        };
        let key = format!("tmdb:{path}?{}", qs(&query));
        let auth;
        let headers: Vec<(&str, &str)> = if self.bearer {
            auth = format!("Bearer {}", self.key);
            vec![
                ("Authorization", auth.as_str()),
                ("Accept", "application/json"),
            ]
        } else {
            query.push(("api_key", self.key.clone()));
            vec![("Accept", "application/json")]
        };
        let url = format!("{}{path}?{}", self.base, qs(&query));
        Ok(serde_json::from_value(
            self.http.get_json(&url, &key, &headers)?,
        )?)
    }

    fn search_tv(&self, show: &str, year: Option<u16>) -> Result<Option<TvResult>> {
        let mut params = vec![("query", show.to_string())];
        if let Some(y) = year {
            params.push(("first_air_date_year", y.to_string()));
        }
        let mut page: Page<TvResult> = self.get("/search/tv", &params)?;
        if page.results.is_empty() && year.is_some() {
            page = self.get("/search/tv", &[("query", show.to_string())])?;
        }
        Ok(best(page.results, |r| {
            let names = [
                r.name.as_str(),
                r.original_name.as_deref().unwrap_or_default(),
            ];
            (
                name_score(show, &names),
                year_score(year, year_of(&r.first_air_date)),
            )
        }))
    }

    /// Canonical show name and year, plus episode titles for SxxEyy episodes.
    pub fn enrich_tv(&self, vars: &mut Vars) -> Result<bool> {
        let Some(show) = vars.get("show").cloned() else {
            return Ok(false);
        };
        let year = vars.get("year").and_then(|y| y.parse().ok());
        let Some(hit) = self.search_tv(&show, year)? else {
            return Ok(false);
        };

        vars.insert("show".into(), hit.name.clone());
        vars.insert("tmdb_id".into(), hit.id.to_string());
        if let Some(y) = year_of(&hit.first_air_date) {
            vars.insert("year".into(), y.to_string());
        }

        let season = vars.get("season").and_then(|s| s.parse::<u32>().ok());
        let first = vars.get("episode").and_then(|e| e.parse::<u32>().ok());
        if vars.contains_key("air_date") {
            return Ok(true);
        }
        if let (Some(season), Some(first)) = (season, first) {
            let last = vars
                .get("episode_end")
                .and_then(|e| e.parse::<u32>().ok())
                .unwrap_or(first);
            let s: Season = self.get(&format!("/tv/{}/season/{season}", hit.id), &[])?;
            let mut titles: Vec<String> = Vec::new();
            for ep in s
                .episodes
                .iter()
                .filter(|e| (first..=last).contains(&e.episode_number))
            {
                if let Some(n) = ep.name.as_deref().map(str::trim).filter(|n| !n.is_empty())
                    && !titles.iter().any(|t| t == n)
                {
                    titles.push(n.to_string());
                }
                if ep.episode_number == first
                    && let Some(d) = &ep.air_date
                {
                    vars.insert("episode_air_date".into(), d.clone());
                }
            }
            if !titles.is_empty() {
                vars.insert("episode_title".into(), titles.join(" & "));
            }
        }
        Ok(true)
    }

    /// Canonical movie title and year.
    pub fn enrich_movie(&self, vars: &mut Vars) -> Result<bool> {
        let Some(title) = vars.get("title").cloned() else {
            return Ok(false);
        };
        let year: Option<u16> = vars.get("year").and_then(|y| y.parse().ok());
        let mut params = vec![("query", title.clone())];
        if let Some(y) = year {
            params.push(("year", y.to_string()));
        }
        let mut page: Page<MovieResult> = self.get("/search/movie", &params)?;
        if page.results.is_empty() && year.is_some() {
            page = self.get("/search/movie", &[("query", title.clone())])?;
        }
        let Some(hit) = best(page.results, |r| {
            let names = [
                r.title.as_str(),
                r.original_title.as_deref().unwrap_or_default(),
            ];
            (
                name_score(&title, &names),
                year_score(year, year_of(&r.release_date)),
            )
        }) else {
            return Ok(false);
        };
        vars.insert("title".into(), hit.title.clone());
        vars.insert("tmdb_id".into(), hit.id.to_string());
        if let Some(y) = year_of(&hit.release_date) {
            vars.insert("year".into(), y.to_string());
        }
        Ok(true)
    }
}

/// The highest-scoring candidate (earliest wins ties: TMDB sorts by relevance). Candidates whose
/// names do not match at all, or whose year is far off, are never chosen.
fn best<T>(items: Vec<T>, score: impl Fn(&T) -> (i32, i32)) -> Option<T> {
    let mut best: Option<(i32, T)> = None;
    for it in items {
        let (name, year) = score(&it);
        if name == 0 || year < 0 {
            continue;
        }
        let total = name + year;
        if best.as_ref().is_none_or(|(b, _)| total > *b) {
            best = Some((total, it));
        }
    }
    best.map(|(_, t)| t)
}
