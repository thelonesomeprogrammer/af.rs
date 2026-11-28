//! Classify files by extension.

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileClass {
    Video,
    Audio,
    Ebook,
    Subtitle,
    Other,
}

const VIDEO: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "wmv", "ts", "m2ts", "mts", "mpg", "mpeg", "webm", "flv",
    "ogv", "vob", "divx", "3gp", "iso", "rmvb",
];
const AUDIO: &[&str] = &[
    "mp3", "m4a", "m4b", "flac", "ogg", "oga", "opus", "aac", "wav", "wma", "aax", "aaxc", "mka",
];
const EBOOK: &[&str] = &[
    "epub", "mobi", "azw", "azw3", "kfx", "pdf", "cbz", "cbr", "cb7", "fb2", "djvu", "lit", "pdb",
];
const SUBTITLE: &[&str] = &["srt", "ass", "ssa", "sub", "idx", "vtt", "sup", "smi"];

pub fn ext_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
}

pub fn classify(path: &Path) -> FileClass {
    let Some(ext) = ext_lower(path) else {
        return FileClass::Other;
    };
    let e = ext.as_str();
    if VIDEO.contains(&e) {
        FileClass::Video
    } else if AUDIO.contains(&e) {
        FileClass::Audio
    } else if EBOOK.contains(&e) {
        FileClass::Ebook
    } else if SUBTITLE.contains(&e) {
        FileClass::Subtitle
    } else {
        FileClass::Other
    }
}

/// Sample clips shipped with scene releases (`sample.mkv`, `movie-sample.mkv`, `Sample/x.mkv`).
pub fn is_sample(rel: &Path) -> bool {
    use std::sync::LazyLock;
    static RE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)(^|[\W_])sample([\W_]|$)").unwrap());
    rel.iter()
        .filter_map(|c| c.to_str())
        .any(|c| RE.is_match(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(classify(Path::new("a.MKV")), FileClass::Video);
        assert_eq!(classify(Path::new("a.m4b")), FileClass::Audio);
        assert_eq!(classify(Path::new("a.epub")), FileClass::Ebook);
        assert_eq!(classify(Path::new("a.en.srt")), FileClass::Subtitle);
        assert_eq!(classify(Path::new("a.nfo")), FileClass::Other);
        assert_eq!(classify(Path::new("noext")), FileClass::Other);
    }

    #[test]
    fn samples() {
        assert!(is_sample(Path::new("Movie.2010/sample.mkv")));
        assert!(is_sample(Path::new("Movie.2010/Sample/movie.mkv")));
        assert!(is_sample(Path::new("movie-sample.mkv")));
        assert!(!is_sample(Path::new("Samples of Life (2010).mkv")));
    }
}
