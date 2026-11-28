//! Sidecar files that follow their main file: subtitles (with their language tags), `.nfo`,
//! artwork and cue sheets.
//!
//! The following count as sidecars:
//! * Same-stem files next to the main file: `Movie.2010.mkv` brings along `Movie.2010.en.srt`,
//!   `Movie.2010.eng.forced.srt`, `Movie.2010.nfo` and `Movie.2010.jpg`.
//! * Release `Subs/` folders: `Subs/2_English.srt` (when the main file is the only video in
//!   its folder) and `Subs/<video stem>/3_English.srt` (season packs).
//! * Folder artwork for movies (`poster.jpg`, `fanart.jpg`, `folder.jpg`, `cover.jpg`), when the
//!   movie is the only video in its folder.

use std::fs;
use std::path::{Path, PathBuf};

use crate::classify::{FileClass, classify, ext_lower, is_sample};
use crate::config::Kind;

const SIDECAR_EXTS: &[&str] = &[
    "srt", "ass", "ssa", "sub", "idx", "vtt", "sup", "smi", "nfo", "jpg", "jpeg", "png", "webp",
    "cue", "opf",
];
const FOLDER_ART: &[&str] = &[
    "poster",
    "fanart",
    "folder",
    "cover",
    "banner",
    "clearlogo",
    "landscape",
    "backdrop",
];

/// Where a sidecar goes, relative to the main file's new location.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// Appended to the main file's new stem: `.en.srt` gives `New Name.en.srt`.
    Suffix(String),
    /// A fixed name in the main file's new folder: `poster.jpg`.
    Named(String),
}

impl Target {
    pub fn path(&self, main_dst: &Path) -> PathBuf {
        let dir = main_dst.parent().unwrap_or(Path::new(""));
        match self {
            Target::Suffix(sfx) => {
                let stem = main_dst
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                dir.join(crate::template::cap_component(
                    &format!("{stem}{sfx}"),
                    None,
                ))
            }
            Target::Named(n) => dir.join(n),
        }
    }
}

fn file_name(p: &Path) -> &str {
    p.file_name().and_then(|n| n.to_str()).unwrap_or_default()
}

fn list(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && !file_name(p).starts_with('.'))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Language names to ISO 639-1, for `Subs/2_English.srt` style names.
fn lang_code(name: &str) -> Option<&'static str> {
    Some(match name.to_ascii_lowercase().as_str() {
        "english" | "eng" => "en",
        "spanish" | "español" | "espanol" | "spa" | "latin american spanish" => "es",
        "french" | "français" | "francais" | "fre" | "fra" => "fr",
        "german" | "deutsch" | "ger" | "deu" => "de",
        "italian" | "italiano" | "ita" => "it",
        "portuguese" | "brazilian portuguese" | "português" | "por" => "pt",
        "dutch" | "nederlands" | "dut" | "nld" => "nl",
        "danish" | "dansk" | "dan" => "da",
        "swedish" | "svenska" | "swe" => "sv",
        "norwegian" | "norsk" | "nor" => "no",
        "finnish" | "suomi" | "fin" => "fi",
        "polish" | "polski" | "pol" => "pl",
        "russian" | "rus" => "ru",
        "japanese" | "jpn" => "ja",
        "chinese" | "chi" | "zho" | "simplified chinese" | "traditional chinese" => "zh",
        "korean" | "kor" => "ko",
        "arabic" | "ara" => "ar",
        "hebrew" | "heb" => "he",
        "turkish" | "tur" => "tr",
        "greek" | "gre" | "ell" => "el",
        "czech" | "cze" | "ces" => "cs",
        "hungarian" | "hun" => "hu",
        "romanian" | "rum" | "ron" => "ro",
        "thai" | "tha" => "th",
        "vietnamese" | "vie" => "vi",
        "indonesian" | "ind" => "id",
        "hindi" | "hin" => "hi",
        "ukrainian" | "ukr" => "uk",
        _ => return None,
    })
}

/// `2_English.srt` gives `en`, `English (SDH).srt` gives `en.sdh`, `Forced.English.srt` gives
/// `en.forced`. Unknown names are kept as they are.
fn subtitle_tag(stem: &str) -> String {
    let s =
        stem.trim_start_matches(|c: char| c.is_ascii_digit() || c == '_' || c == ' ' || c == '.');
    let lower = s.to_ascii_lowercase();
    let mut flags = Vec::new();
    for f in ["forced", "sdh", "cc"] {
        if lower.contains(f) {
            flags.push(f);
        }
    }
    let words: Vec<&str> = s
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| {
            !w.is_empty() && !["forced", "sdh", "cc"].contains(&w.to_ascii_lowercase().as_str())
        })
        .collect();
    let lang = lang_code(&words.join(" ")).or_else(|| words.iter().find_map(|w| lang_code(w)));
    let mut tag = match lang {
        Some(l) => l.to_string(),
        None if words.is_empty() => String::new(),
        None => words.join("."),
    };
    for f in flags {
        if !tag.is_empty() {
            tag.push('.');
        }
        tag.push_str(f);
    }
    tag
}

fn is_only_video(main: &Path, dir: &Path) -> bool {
    list(dir)
        .iter()
        .filter(|p| classify(p) == FileClass::Video && !is_sample(p))
        .all(|p| p == main)
}

/// Sidecars of `main` (a video, ebook or single-file audiobook) and where each one goes.
pub fn find(main: &Path, kind: Kind) -> Vec<(PathBuf, Target)> {
    let Some(dir) = main.parent() else {
        return Vec::new();
    };
    let stem = main
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if stem.is_empty() || kind == Kind::Generic {
        return Vec::new();
    }
    let mut out: Vec<(PathBuf, Target)> = Vec::new();
    let prefix = format!("{stem}.");

    // Same-stem sidecars next to the file.
    for p in list(dir) {
        if p == main {
            continue;
        }
        let name = file_name(&p);
        if let Some(rest) = name.strip_prefix(&prefix)
            && ext_lower(&p).is_some_and(|e| SIDECAR_EXTS.contains(&e.as_str()))
        {
            out.push((p.clone(), Target::Suffix(format!(".{rest}"))));
        }
    }

    if matches!(kind, Kind::Movie | Kind::Tv) {
        let only = is_only_video(main, dir);
        // Release subtitle folders.
        let mut subs = Vec::new();
        for sub_dir in ["Subs", "subs", "Subtitles", "subtitles", "Sub", "sub"] {
            let base = dir.join(sub_dir);
            if !base.is_dir() {
                continue;
            }
            subs.extend(list(&base.join(stem)));
            if only {
                subs.extend(list(&base));
            }
            break;
        }
        let mut used: Vec<String> = out
            .iter()
            .filter_map(|(_, t)| match t {
                Target::Suffix(s) => Some(s.clone()),
                Target::Named(_) => None,
            })
            .collect();
        for p in subs {
            if classify(&p) != FileClass::Subtitle {
                continue;
            }
            let ext = ext_lower(&p).unwrap_or_default();
            let tag = subtitle_tag(p.file_stem().and_then(|s| s.to_str()).unwrap_or_default());
            let base = if tag.is_empty() {
                String::new()
            } else {
                format!(".{tag}")
            };
            let mut sfx = format!("{base}.{ext}");
            let mut n = 2;
            while used.contains(&sfx) {
                sfx = format!("{base}.{n}.{ext}");
                n += 1;
            }
            used.push(sfx.clone());
            out.push((p, Target::Suffix(sfx)));
        }

        // Folder artwork belongs to a movie that has its folder to itself.
        if kind == Kind::Movie && only {
            for p in list(dir) {
                let s = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if FOLDER_ART.contains(&s.as_str())
                    && ext_lower(&p)
                        .is_some_and(|e| matches!(e.as_str(), "jpg" | "jpeg" | "png" | "webp"))
                    && !out.iter().any(|(q, _)| q == &p)
                {
                    out.push((p.clone(), Target::Named(file_name(&p).to_ascii_lowercase())));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtitle_tags() {
        assert_eq!(subtitle_tag("2_English"), "en");
        assert_eq!(subtitle_tag("3_English (SDH)"), "en.sdh");
        assert_eq!(subtitle_tag("Forced.English"), "en.forced");
        assert_eq!(subtitle_tag("14_Brazilian Portuguese"), "pt");
        assert_eq!(subtitle_tag("Klingon"), "Klingon");
        assert_eq!(subtitle_tag("1"), "");
    }

    #[test]
    fn target_paths() {
        let main = Path::new("/lib/Movie (2010)/Movie (2010).mkv");
        assert_eq!(
            Target::Suffix(".en.srt".into()).path(main),
            Path::new("/lib/Movie (2010)/Movie (2010).en.srt")
        );
        assert_eq!(
            Target::Named("poster.jpg".into()).path(main),
            Path::new("/lib/Movie (2010)/poster.jpg")
        );
    }
}
