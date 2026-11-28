//! TV episode names: `S01E02`, `1x02`, `S01E01E02`, `Season 1 Episode 2`, air dates,
//! anime absolute numbers, and bare episode numbers inside season folders.

use std::path::Path;

use super::common::{clean_title, first_tag_pos, re, split_year, tags};
use crate::template::Vars;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TvInfo {
    pub show: String,
    pub year: Option<u16>,
    pub season: Option<u32>,
    pub episodes: Vec<u32>,
    pub absolute: Option<u32>,
    /// `YYYY-MM-DD` for daily shows.
    pub air_date: Option<String>,
    pub episode_title: Option<String>,
}

impl TvInfo {
    pub fn into_vars(self, v: &mut Vars) {
        v.insert("show".into(), self.show);
        if let Some(y) = self.year {
            v.insert("year".into(), y.to_string());
        }
        if let Some(s) = self.season {
            v.insert("season".into(), s.to_string());
        }
        if let Some(&e) = self.episodes.first() {
            v.insert("episode".into(), e.to_string());
        }
        if self.episodes.len() > 1
            && let Some(&last) = self.episodes.last()
        {
            v.insert("episode_end".into(), last.to_string());
        }
        if let Some(a) = self.absolute {
            v.insert("absolute".into(), a.to_string());
        }
        if let Some(d) = self.air_date {
            v.insert("air_date".into(), d);
        }
        if let Some(t) = self.episode_title {
            v.insert("episode_title".into(), t);
        }
    }
}

struct Hit {
    start: usize,
    end: usize,
    season: Option<u32>,
    episodes: Vec<u32>,
    absolute: Option<u32>,
    air_date: Option<String>,
}

fn nums(s: &str) -> impl Iterator<Item = u32> + '_ {
    re!(r"\d+")
        .find_iter(s)
        .filter_map(|m| m.as_str().parse().ok())
}

fn find_episode(s: &str) -> Option<Hit> {
    // S01E02, S01E02E03, S01E02-E03, S01E02-03, S01 E02
    if let Some(c) = re!(r"(?i)(?:^|[\s.\-_\[\(])s(\d{1,4})[\s.\-_]?e(\d{1,4})((?:(?:[\s.\-_]?-?[\s.\-_]?e|-)\d{1,4}\b)*)")
        .captures(s)
    {
        let m = c.get(0)?;
        let mut episodes = vec![c[2].parse().ok()?];
        episodes.extend(nums(&c[3]));
        return Some(Hit {
            start: c.get(1)?.start().saturating_sub(1),
            end: m.end(),
            season: c[1].parse().ok(),
            episodes,
            absolute: None,
            air_date: None,
        });
    }
    // 1x02, 1x02-1x03, 1x02x03
    if let Some(c) = re!(
        r"(?i)(?:^|[\s.\-_\[\(])(\d{1,2})x(\d{2,3})\b((?:[\s.\-_]?(?:-|x)(?:\d{1,2}x)?\d{2,3}\b)*)"
    )
    .captures(s)
    {
        let mut episodes: Vec<u32> = vec![c[2].parse().ok()?];
        episodes.extend(
            re!(r"(?i)(?:^|x|-)(\d{2,3})\b")
                .captures_iter(&c[3])
                .filter_map(|x| x[1].parse::<u32>().ok()),
        );
        return Some(Hit {
            start: c.get(1)?.start(),
            end: c.get(0)?.end(),
            season: c[1].parse().ok(),
            episodes,
            absolute: None,
            air_date: None,
        });
    }
    // Season 1 Episode 2
    if let Some(c) =
        re!(r"(?i)season[\s.\-_]?(\d{1,2})[\s.\-_,]*(?:episode|ep)[\s.\-_]?(\d{1,3})\b").captures(s)
    {
        return Some(Hit {
            start: c.get(0)?.start(),
            end: c.get(0)?.end(),
            season: c[1].parse().ok(),
            episodes: vec![c[2].parse().ok()?],
            absolute: None,
            air_date: None,
        });
    }
    // 2024.05.01 / 2024-05-01
    if let Some(c) =
        re!(r"(?:^|[\s.\-_\[\(])((?:19|20)\d{2})[\s.\-_](\d{2})[\s.\-_](\d{2})\b").captures(s)
    {
        let (y, m, d): (u32, u32, u32) =
            (c[1].parse().ok()?, c[2].parse().ok()?, c[3].parse().ok()?);
        if (1..=12).contains(&m) && (1..=31).contains(&d) {
            return Some(Hit {
                start: c.get(1)?.start(),
                end: c.get(0)?.end(),
                season: Some(y),
                episodes: vec![],
                absolute: None,
                air_date: Some(format!("{y:04}-{m:02}-{d:02}")),
            });
        }
    }
    // Anime: "[Group] Show - 05 [1080p]", "Show - 1071 (720p)", "Show - 05v2"
    if let Some(c) = re!(r"^(?:\[[^\]]+\]\s*)?.+?\s-\s(\d{2,4})(v\d)?(?:\s|\[|\(|$)").captures(s) {
        let n: u32 = c[1].parse().ok()?;
        let looks_like_year = (1900..2100).contains(&n) && c[1].len() == 4;
        if !looks_like_year {
            let g = c.get(1)?;
            return Some(Hit {
                start: g.start().saturating_sub(3),
                end: c.get(2).unwrap_or(g).end(),
                season: None,
                episodes: vec![],
                absolute: Some(n),
                air_date: None,
            });
        }
    }
    None
}

/// Season number from a folder name: `Season 1`, `S01`, `Staffel 2`, or a season pack like
/// `Show.Name.S02.1080p.WEB-DL`. Returns (season, show part before the marker).
fn season_dir(name: &str) -> Option<(u32, String)> {
    if let Some(c) = re!(r"(?i)^(?:season|series|staffel|saison|temporada|s)[\s.\-_]?(\d{1,3})$")
        .captures(name.trim())
    {
        return Some((c[1].parse().ok()?, String::new()));
    }
    if let Some(c) =
        re!(r"(?i)^(.*?)(?:^|[\s.\-_])(?:s(\d{1,2})|season[\s.\-_]?(\d{1,2}))(?:[\s.\-_]|$)")
            .captures(name)
    {
        let n = c.get(2).or(c.get(3))?.as_str().parse().ok()?;
        return Some((n, clean_title(&c[1])));
    }
    None
}

/// Show name from the directories containing the file, innermost first.
fn show_from_dirs(dirs: &[&str]) -> Option<String> {
    for d in dirs.iter().rev() {
        match season_dir(d) {
            Some((_, show)) if !show.is_empty() => return Some(show),
            Some(_) => continue,
            None => {
                let cut = &d[..first_tag_pos(d).unwrap_or(d.len())];
                let t = clean_title(cut);
                if !t.is_empty() {
                    return Some(t);
                }
            }
        }
    }
    None
}

/// Parse a TV episode from a path relative to the watch input.
pub fn parse(rel: &Path) -> Option<TvInfo> {
    let stem = rel.file_stem()?.to_str()?;
    let dirs: Vec<&str> = rel
        .parent()
        .into_iter()
        .flat_map(|p| p.iter())
        .filter_map(|c| c.to_str())
        .collect();

    let (hit, bare) = match find_episode(stem) {
        Some(h) => (h, false),
        None => {
            // A bare "05 - Title" or "E05" inside a season folder.
            let (season, _) = dirs.last().and_then(|d| season_dir(d))?;
            let c =
                re!(r"(?i)^(?:e|ep|episode)?[\s.\-_]?(\d{1,3})(?:[\s.\-_]|$)").captures(stem)?;
            let m = c.get(0)?;
            (
                Hit {
                    start: 0,
                    end: m.end(),
                    season: Some(season),
                    episodes: vec![c[1].parse().ok()?],
                    absolute: None,
                    air_date: None,
                },
                true,
            )
        }
    };

    let before = if bare { "" } else { &stem[..hit.start] };
    let before = &before[..first_tag_pos(before).unwrap_or(before.len())];
    let (mut show, mut year) = split_year(before);
    let dir_show = show_from_dirs(&dirs);
    if show.is_empty() {
        let (s, y) = split_year(dir_show.as_deref()?);
        show = s;
        year = y;
    } else if year.is_none()
        && let Some(ds) = &dir_show
    {
        // "Doctor Who (2005)/Season 1/Doctor.Who.S01E01.mkv" takes the year from the folder.
        let (s, y) = split_year(ds);
        if s.eq_ignore_ascii_case(&show) {
            year = y;
        }
    }
    if show.is_empty() {
        return None;
    }

    let episode_title = episode_title(stem, &stem[hit.end.min(stem.len())..]);
    Some(TvInfo {
        show,
        year,
        season: hit.season,
        episodes: hit.episodes,
        absolute: hit.absolute,
        air_date: hit.air_date,
        episode_title,
    })
}

fn episode_title(stem: &str, tail: &str) -> Option<String> {
    let mut t = &tail[..first_tag_pos(tail).unwrap_or(tail.len())];
    if let Some(i) = t.find(['[', '(']) {
        t = &t[..i];
    }
    // Drop a trailing "-GROUP".
    let group = tags(stem).group;
    if let Some(g) = &group
        && let Some(x) = t.strip_suffix(&format!("-{g}"))
    {
        t = x;
    }
    let t = clean_title(t);
    let t = t.trim_start_matches(['-', ' ']).trim();
    if t.is_empty() || t.chars().all(|c| c.is_ascii_digit() || c == ' ') || t.len() < 2 {
        None
    } else {
        Some(t.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> TvInfo {
        parse(Path::new(s)).unwrap_or_else(|| panic!("no parse: {s}"))
    }

    #[test]
    fn sxxeyy() {
        let t = p("The.Office.US.S02E05.Halloween.720p.WEB-DL.x264-GRP.mkv");
        assert_eq!(t.show, "The Office US");
        assert_eq!((t.season, t.episodes.clone()), (Some(2), vec![5]));
        assert_eq!(t.episode_title.as_deref(), Some("Halloween"));
    }

    #[test]
    fn multi_episode() {
        assert_eq!(p("Show.S01E01E02.mkv").episodes, vec![1, 2]);
        assert_eq!(p("Show.S01E01-E03.mkv").episodes, vec![1, 3]);
        assert_eq!(p("Show - S01E01-02 - Title.mkv").episodes, vec![1, 2]);
        assert_eq!(p("Show.S01E01-1080p.mkv").episodes, vec![1]);
    }

    #[test]
    fn nxm_and_words() {
        let t = p("Futurama 3x05 A Tale of Two Santas.avi");
        assert_eq!(
            (t.show.as_str(), t.season, t.episodes[0]),
            ("Futurama", Some(3), 5)
        );
        let t = p("Lost Season 2 Episode 3.mkv");
        assert_eq!(
            (t.show.as_str(), t.season, t.episodes[0]),
            ("Lost", Some(2), 3)
        );
        assert!(parse(Path::new("Movie.1920x1080.mkv")).is_none());
    }

    #[test]
    fn year_in_show_and_folder() {
        let t = p("Doctor.Who.2005.S01E01.Rose.mkv");
        assert_eq!((t.show.as_str(), t.year), ("Doctor Who", Some(2005)));
        let t = p("Doctor Who (2005)/Season 1/Doctor.Who.S01E01.mkv");
        assert_eq!((t.show.as_str(), t.year), ("Doctor Who", Some(2005)));
    }

    #[test]
    fn dates() {
        let t = p("The.Daily.Show.2024.05.01.Guest.Name.720p.WEB.h264-GRP.mkv");
        assert_eq!(t.air_date.as_deref(), Some("2024-05-01"));
        assert_eq!(t.season, Some(2024));
        assert_eq!(t.show, "The Daily Show");
    }

    #[test]
    fn anime_absolute() {
        let t = p("[SubsPlease] Sousou no Frieren - 05 (1080p) [ABCD1234].mkv");
        assert_eq!(
            (t.show.as_str(), t.absolute, t.season),
            ("Sousou no Frieren", Some(5), None)
        );
        assert!(parse(Path::new("Some Movie - 2010.mkv")).is_none());
    }

    #[test]
    fn season_folders() {
        let t = p("Breaking Bad/Season 2/05 - Breakage.mkv");
        assert_eq!(
            (t.show.as_str(), t.season, t.episodes[0]),
            ("Breaking Bad", Some(2), 5)
        );
        assert_eq!(t.episode_title.as_deref(), Some("Breakage"));
        let t = p("Breaking.Bad.S03.1080p.BluRay.x264-GRP/E07.mkv");
        assert_eq!(
            (t.show.as_str(), t.season, t.episodes[0]),
            ("Breaking Bad", Some(3), 7)
        );
        let t = p("Show Name/S01E02.mkv");
        assert_eq!(t.show, "Show Name");
        assert!(
            parse(Path::new("S01E02.mkv")).is_none(),
            "no show name anywhere"
        );
        assert!(
            parse(Path::new("Random/05 - Track.mkv")).is_none(),
            "not a season folder"
        );
    }
}
