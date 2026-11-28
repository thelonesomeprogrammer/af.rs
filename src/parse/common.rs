//! Tokens shared by the parsers: release tags (resolution, source, codec, ...) and title cleanup.

use std::sync::LazyLock;

use regex::Regex;

use crate::template::Vars;

macro_rules! re {
    ($s:expr) => {{
        static RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($s).unwrap());
        &*RE
    }};
}
pub(crate) use re;

/// Release tags found in a name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tags {
    pub resolution: Option<String>,
    pub source: Option<String>,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
    pub hdr: Option<String>,
    pub edition: Option<String>,
    pub group: Option<String>,
}

impl Tags {
    pub fn into_vars(self, v: &mut Vars) {
        let pairs = [
            ("resolution", self.resolution),
            ("source", self.source),
            ("vcodec", self.vcodec),
            ("acodec", self.acodec),
            ("hdr", self.hdr),
            ("edition", self.edition),
            ("group", self.group),
        ];
        for (k, val) in pairs {
            if let Some(val) = val {
                v.insert(k.into(), val);
            }
        }
    }
}

const B: &str = r"(?:^|[\s.\-_\[\(])"; // token start
const E: &str = r"(?:$|[\s.\-_\]\)])"; // token end

fn tok(body: &str) -> String {
    format!(r"(?i){B}({body}){E}")
}

static RESOLUTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&tok(r"2160p|1080[pi]|720p|576[pi]|480[pi]|4k|uhd")).unwrap());
static SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&tok(
        r"blu-?ray|bd-?rip|br-?rip|bdremux|remux|web-?dl|web-?rip|(?-i:WEB|AMZN|NF|DSNP|HMAX|ATVP|HULU|CAM)|hdtv|pdtv|sdtv|dvd-?rip|dvd(?:-?r|5|9)?|hd-?rip|hdcam|camrip|telesync|ts-?rip|hdts|screener|vhs-?rip|laserdisc",
    ))
    .unwrap()
});
static VCODEC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&tok(
        r"[xh]\.?26[45]|hevc|avc|xvid|divx|av1|vp9|mpeg-?2|vc-?1",
    ))
    .unwrap()
});
static ACODEC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&tok(
        r"dts(?:-?hd|-?x|-?ma)?|truehd|atmos|e?-?ac-?3|dd\+?p?(?:[257]\.[01])?|aac(?:[257]\.[01])?|flac|opus|mp3|lpcm|pcm",
    ))
    .unwrap()
});
static HDR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&tok(r"hdr10\+?|hdr|(?-i:DV)|dovi|dolby[ .]vision|hlg|sdr")).unwrap()
});
static EDITION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&tok(
        r"extended(?:[ .]cut|[ .]edition)?|director'?s[ .]cut|unrated|uncut|remastered|theatrical(?:[ .]cut)?|imax|criterion|special[ .]edition|final[ .]cut|ultimate[ .]edition",
    ))
    .unwrap()
});
/// Words that are release noise but not quality tags.
static NOISE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&tok(
        r"proper|repack\d?|rerip|internal|(?-i:LIMITED|COMPLETE|REAL)|multi|dual(?:[ .]audio)?|dubbed|subbed|hardsub|vostfr|truefrench|french|german|ita|spanish|latino|nordic|swedish|danish|norwegian|finnish|dutch|rus|hindi|korean|kor|jap|eng|10bit|8bit|hi10p?|60fps|3d|h?sbs|retail|readnfo|nfofix",
    ))
    .unwrap()
});

fn first(re: &Regex, s: &str) -> Option<(usize, String)> {
    re.captures(s)
        .and_then(|c| c.get(1))
        .map(|m| (m.start(), m.as_str().to_string()))
}

/// Byte offset of the first release tag (quality, codec, noise, ...) in `s`, if any.
pub fn first_tag_pos(s: &str) -> Option<usize> {
    [
        &*RESOLUTION,
        &*SOURCE,
        &*VCODEC,
        &*ACODEC,
        &*HDR,
        &*NOISE,
        &*EDITION,
    ]
    .iter()
    .filter_map(|re| re.captures(s).and_then(|c| c.get(1)).map(|m| m.start()))
    .min()
}

/// Extract release tags from a (raw, un-normalized) name.
pub fn tags(name: &str) -> Tags {
    let norm = |s: String| s.replace('.', " ");
    let resolution = first(&RESOLUTION, name).map(|(_, s)| {
        let l = s.to_ascii_lowercase();
        match l.as_str() {
            "4k" | "uhd" => "2160p".into(),
            _ => l,
        }
    });
    let source = first(&SOURCE, name).map(|(_, s)| canonical_source(&s));
    let vcodec = first(&VCODEC, name).map(|(_, s)| s.replace('.', "").to_ascii_lowercase());
    let acodec = first(&ACODEC, name).map(|(_, s)| s.to_ascii_uppercase());
    let hdr = first(&HDR, name).map(|(_, s)| norm(s).to_ascii_uppercase());
    let edition = first(&EDITION, name).map(|(_, s)| title_case(&norm(s).to_lowercase()));
    let group = re!(r"-([A-Za-z0-9]{2,15})(?:\[[^\]]*\])?$")
        .captures(name)
        .map(|c| c[1].to_string())
        .or_else(|| {
            re!(r"^\[([^\]]{2,30})\]")
                .captures(name)
                .map(|c| c[1].trim().to_string())
        });
    // A trailing "-1080p" or "-x264" is not a release group.
    let group = group.filter(|g| first_tag_pos(&format!(".{g}.")).is_none());
    Tags {
        resolution,
        source,
        vcodec,
        acodec,
        hdr,
        edition,
        group,
    }
}

fn canonical_source(s: &str) -> String {
    let l = s.to_ascii_lowercase().replace('-', "");
    match l.as_str() {
        "bluray" | "bdrip" | "brrip" => "BluRay".into(),
        "bdremux" | "remux" => "Remux".into(),
        "webdl" | "web" | "amzn" | "nf" | "dsnp" | "hmax" | "atvp" | "hulu" => "WEB-DL".into(),
        "webrip" => "WEBRip".into(),
        "hdtv" | "pdtv" | "sdtv" => "HDTV".into(),
        "dvdrip" | "dvd" | "dvdr" | "dvd5" | "dvd9" => "DVD".into(),
        _ => s.to_ascii_uppercase(),
    }
}

/// Turn a scene-style name fragment into a readable title:
/// `The.Office.US` becomes `The Office US`, and `marvels_agents_of_s.h.i.e.l.d` becomes
/// `Marvels Agents Of S.H.I.E.L.D.`.
pub fn clean_title(s: &str) -> String {
    // Leading "[Group]" tags and bracketed junk.
    let s = re!(r"^\s*(\[[^\]]*\]\s*)+").replace(s, "");
    let s = re!(r"\[[^\]]*\]|\{[^}]*\}").replace_all(&s, " ");
    // Keep the dots of acronyms like S.H.I.E.L.D. or U.S.
    let s = re!(r"(^|[\s._\-\(\[])((?:[A-Za-z]\.){2,}[A-Za-z]?)")
        .replace_all(&s, |c: &regex::Captures| {
            format!("{}{}", &c[1], c[2].to_uppercase().replace('.', "\u{1}"))
        });
    let s = s.replace(['.', '_'], " ");
    let s = re!(r"\s+").replace_all(&s, " ");
    let s = s.trim_matches(|c: char| {
        c.is_whitespace() || matches!(c, '-' | '(' | '[' | ',' | '~' | '+')
    });
    let s = s.trim_end_matches(|c: char| c == ')' && !s.contains('('));
    let s = s.trim();
    fix_case(s)
}

/// Title-case names written in a single case ("BREAKING BAD", "the office"). Acronym dots
/// protected with `\u{1}` (from [`clean_title`]) are ignored for the check, keep their upper
/// case, and are turned back into dots.
pub fn fix_case(s: &str) -> String {
    let plain: String = s
        .split(' ')
        .filter(|w| !w.contains('\u{1}'))
        .collect::<Vec<_>>()
        .join(" ");
    // All-caps single words ("WALL-E", "MASH") are kept; all-caps phrases are not.
    let single_case = plain.chars().any(char::is_alphabetic)
        && (plain == plain.to_lowercase()
            || (plain == plain.to_uppercase() && plain.contains(' ')));
    let out = if single_case {
        let lowered = s
            .split(' ')
            .map(|w| {
                if w.contains('\u{1}') {
                    w.to_string()
                } else {
                    w.to_lowercase()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        title_case(&lowered)
    } else {
        s.to_string()
    };
    out.replace('\u{1}', ".")
}

/// Capitalize each word, except for short articles and prepositions after the first word.
pub fn title_case(s: &str) -> String {
    const SMALL: &[&str] = &[
        "a", "an", "and", "as", "at", "but", "by", "for", "in", "of", "on", "or", "the", "to",
        "vs", "with",
    ];
    s.split(' ')
        .enumerate()
        .map(|(i, w)| {
            if i > 0 && SMALL.contains(&w) {
                return w.to_string();
            }
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c).collect(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Split a trailing year off a title: `Doctor Who (2005)` becomes (`Doctor Who`, 2005).
pub fn split_year(title: &str) -> (String, Option<u16>) {
    let trimmed = title.trim_end_matches([' ', '.', '-', '_']);
    if let Some(c) = re!(r"^(.+?)[\s.\-_]*[\(\[]?((?:19|20)\d{2})[\)\]]?$").captures(trimmed) {
        let t = clean_title(&c[1]);
        if !t.is_empty() {
            return (t, c[2].parse().ok());
        }
    }
    (clean_title(title), None)
}

/// Parse multi-part markers (`cd1`, `part 2`, `pt3`, `disc1`) at the end of a name.
pub fn part(s: &str) -> Option<(usize, u32)> {
    re!(r"(?i)[\s.\-_\[\(](?:cd|dvd|part|pt|disc|disk)[\s.\-_]?(\d{1,2})(?:[\s.\-_\]\)]|$)")
        .captures(s)
        .map(|c| (c.get(0).unwrap().start(), c[1].parse().unwrap_or(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_extraction() {
        let t = tags("Movie.Name.2019.2160p.UHD.BluRay.x265.10bit.HDR.DTS-HD.MA.5.1-SWTYBLZ");
        assert_eq!(t.resolution.as_deref(), Some("2160p"));
        assert_eq!(t.source.as_deref(), Some("BluRay"));
        assert_eq!(t.vcodec.as_deref(), Some("x265"));
        assert_eq!(t.hdr.as_deref(), Some("HDR"));
        assert_eq!(t.group.as_deref(), Some("SWTYBLZ"));
        let t = tags("Show.S01E01.720p.WEB-DL.DDP5.1.H.264-NTb");
        assert_eq!(t.source.as_deref(), Some("WEB-DL"));
        assert_eq!(t.vcodec.as_deref(), Some("h264"));
        assert_eq!(t.acodec.as_deref(), Some("DDP5.1"));
        assert_eq!(t.group.as_deref(), Some("NTb"));
        let t = tags("[SubsPlease] Frieren - 05 (1080p) [ABCD1234]");
        assert_eq!(t.group.as_deref(), Some("SubsPlease"));
        assert_eq!(tags("Movie.2010.x264").group, None);
        assert_eq!(
            tags("Movie.2010.Directors.Cut.1080p").edition.as_deref(),
            Some("Directors Cut")
        );
    }

    #[test]
    fn titles() {
        assert_eq!(clean_title("The.Office.US"), "The Office US");
        assert_eq!(
            clean_title("marvels_agents_of_s.h.i.e.l.d"),
            "Marvels Agents of S.H.I.E.L.D"
        );
        assert_eq!(clean_title("[HorribleSubs] Some Show - "), "Some Show");
        assert_eq!(clean_title("BREAKING BAD"), "Breaking Bad");
        assert_eq!(clean_title("WALL-E"), "WALL-E");
        assert_eq!(
            clean_title("Agents.of.S.H.I.E.L.D."),
            "Agents of S.H.I.E.L.D."
        );
        assert_eq!(clean_title("  "), "");
        assert_eq!(
            split_year("Doctor.Who.2005"),
            ("Doctor Who".into(), Some(2005))
        );
        assert_eq!(
            split_year("Doctor Who (2005)"),
            ("Doctor Who".into(), Some(2005))
        );
        assert_eq!(split_year("1917"), ("1917".into(), None));
        assert_eq!(split_year("Lost"), ("Lost".into(), None));
    }

    #[test]
    fn parts() {
        assert_eq!(part("Movie.2010.CD2").map(|p| p.1), Some(2));
        assert_eq!(part("Movie (2010) - Part 1").map(|p| p.1), Some(1));
        assert_eq!(part("Partners"), None);
    }

    #[test]
    fn tag_position() {
        assert_eq!(first_tag_pos("Show.S01E01.Pilot.720p.HDTV"), Some(18));
        assert_eq!(first_tag_pos("Just A Title"), None);
    }
}
