//! Telling audiobooks from music. In a `kind = "auto"` watch, a folder of mp3 files (or a lone
//! mp3) could be either, so it is only treated as an audiobook on a positive signal:
//!
//! 1. an audiobook word in its name: `audiobook`, `unabridged`, `narrated by`, an ASIN, ...;
//! 2. an audiobook genre tag: `Audiobook`, `Spoken Word`, `Speech`, ...;
//! 3. chapter file names: `Chapter 01.mp3`, `01 - Kapitel 1.mp3` (most of the files);
//! 4. a long play time: at least 4 hours in all, or at least 2 hours across several files
//!    averaging 15 minutes or more (music albums run well under that).
//!
//! `.m4b`/`.aax` files are audiobooks by format and do not go through this.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::store::{self, Store};

use crate::meta::embedded::{self, find_asin};
use crate::parse::common::re;

/// Total play time that makes a release an audiobook on its own.
pub const LONG: Duration = Duration::from_secs(4 * 3600);
/// Total play time that does, when the files are long too (chapters, not songs).
pub const MEDIUM: Duration = Duration::from_secs(2 * 3600);
pub const LONG_TRACK: Duration = Duration::from_secs(15 * 60);

/// An audiobook word in any path component or file name.
pub fn name_marker<'a>(names: impl IntoIterator<Item = &'a str>) -> bool {
    names.into_iter().any(|n| {
        re!(r"(?i)\b(?:audio[\s._-]?books?|(?:un)?abridged|(?:narrated|read)[\s._]+by|h(?:ö|oe)rbuch|livre[\s._]+audio)\b")
            .is_match(n)
            || find_asin(n).is_some()
    })
}

/// A genre tag used for audiobooks.
pub fn audiobook_genre(genre: &str) -> bool {
    re!(r"(?i)audio[\s._-]?book|spoken[\s._-]?word|\bspeech\b|h(?:ö|oe)rbuch|livre[\s._]+audio")
        .is_match(genre)
}

/// A chapter file name: `Chapter 01`, `01 - Chapter 1 - The Beginning`, `Kapitel 3`.
pub fn chapter_name(stem: &str) -> bool {
    re!(r"(?i)\b(?:chapter|chap\.?|ch\.?|kapitel|chapitre|cap[ií]tulo|hoofdstuk)[\s._-]*\d+")
        .is_match(stem)
}

/// Does a play time look like a book? `files` is the number of audio files it is spread over.
pub fn long_enough(total: Duration, files: usize) -> bool {
    total >= LONG
        || (files >= 2
            && total >= MEDIUM
            && total / u32::try_from(files).unwrap_or(u32::MAX) >= LONG_TRACK)
}

/// Is this unit an audiobook rather than music? `rel` is the unit's path relative to the watch
/// input (a folder, or a lone file); `audio` are its audio files. Reads tags and play times
/// only when the names say nothing, and remembers the answer until the files change.
pub fn looks_like_audiobook(rel: &Path, audio: &[PathBuf]) -> bool {
    let Some(first) = audio.first() else {
        return false;
    };
    let names = rel
        .iter()
        .filter_map(|c| c.to_str())
        .chain(audio.iter().filter_map(|f| f.file_stem()?.to_str()));
    if name_marker(names) {
        return true;
    }
    let chapters = audio
        .iter()
        .filter_map(|f| f.file_stem()?.to_str())
        .filter(|s| chapter_name(s))
        .count();
    if audio.len() >= 2 && chapters * 2 >= audio.len() {
        return true;
    }

    // The rest reads the files: cache it, since music stays in the input and is seen on
    // every scan. In memory first, then in the database so a restart does not re-read every
    // music folder.
    static CACHE: Mutex<Option<HashMap<PathBuf, (Stamp, bool)>>> = Mutex::new(None);
    let stamp = stamp(audio);
    if let Some((s, v)) = CACHE.lock().unwrap().as_ref().and_then(|c| c.get(first))
        && *s == stamp
    {
        return *v;
    }
    let key = first.to_string_lossy();
    let db = scan_store();
    let stored = db
        .as_ref()
        .and_then(|db| db.get::<ScanEntry>(store::SCAN_CACHE, &key).ok().flatten())
        .filter(|e| e.stamp == stamp);
    let verdict = match stored {
        Some(e) => e.verdict,
        None => {
            let verdict = read_signals(audio);
            if let Some(db) = &db
                && let Err(e) = db.put(store::SCAN_CACHE, &key, 0, &ScanEntry { stamp, verdict })
            {
                tracing::warn!("cannot write scan cache: {e:#}");
            }
            verdict
        }
    };
    let mut cache = CACHE.lock().unwrap();
    let cache = cache.get_or_insert_with(HashMap::new);
    if cache.len() > 10_000 {
        cache.clear();
    }
    cache.insert(first.clone(), (stamp, verdict));
    verdict
}

#[derive(Serialize, Deserialize)]
struct ScanEntry {
    stamp: Stamp,
    verdict: bool,
}

/// The database used for the persistent scan cache. Held weakly, so the engine that owns
/// the store decides when it closes.
static SCAN_STORE: RwLock<Option<Weak<Store>>> = RwLock::new(None);

/// Use `store` for the persistent audiobook scan cache (set by [`crate::pipeline::Engine`]).
pub fn set_scan_store(store: &Arc<Store>) {
    *SCAN_STORE.write().unwrap() = Some(Arc::downgrade(store));
}

fn scan_store() -> Option<Arc<Store>> {
    SCAN_STORE.read().unwrap().as_ref()?.upgrade()
}

/// Number of files, total size and newest modification time.
type Stamp = (usize, u64, u64);

fn stamp(audio: &[PathBuf]) -> Stamp {
    audio
        .iter()
        .filter_map(|f| crate::journal::fingerprint(f))
        .fold((audio.len(), 0, 0), |(n, size, mtime), (s, m)| {
            (n, size + s, mtime.max(m))
        })
}

fn read_signals(audio: &[PathBuf]) -> bool {
    let mut total = Duration::ZERO;
    for (i, f) in audio.iter().enumerate() {
        let info = match embedded::audio_info(f) {
            Ok(i) => i,
            Err(e) => {
                tracing::debug!("{e:#}");
                continue;
            }
        };
        if i == 0 && info.genre.as_deref().is_some_and(audiobook_genre) {
            return true;
        }
        total += info.duration;
        if total >= LONG {
            return true;
        }
    }
    long_enough(total, audio.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers() {
        assert!(name_marker(["Andy Weir - Project Hail Mary (Unabridged)"]));
        assert!(name_marker(["audiobooks", "Project Hail Mary"]));
        assert!(name_marker(["Project.Hail.Mary.AudioBook.MP3"]));
        assert!(name_marker(["Project Hail Mary, Narrated by Ray Porter"]));
        assert!(name_marker(["Project Hail Mary [B08G9PRS1K]"]));
        assert!(!name_marker(["Pink Floyd - The Wall (1979) [MP3 320]"]));
        assert!(!name_marker(["Radiohead - OK Computer", "01 - Airbag"]));
    }

    #[test]
    fn genres_and_chapters() {
        assert!(audiobook_genre("Audiobook"));
        assert!(audiobook_genre("Spoken Word"));
        assert!(audiobook_genre("Hörbuch"));
        assert!(!audiobook_genre("Rock"));
        assert!(chapter_name("Chapter 01"));
        assert!(chapter_name("01 - Chapter 1 - The Beginning"));
        assert!(chapter_name("Kapitel_03"));
        assert!(!chapter_name("01 - Airbag"));
        assert!(!chapter_name("Chapterhouse Dune"));
    }

    #[test]
    fn play_time() {
        let h = |x: u64| Duration::from_secs(x * 3600);
        assert!(long_enough(h(5), 1));
        assert!(long_enough(h(3), 10));
        assert!(!long_enough(h(3), 1));
        assert!(!long_enough(Duration::from_secs(45 * 60), 12));
        // A long box set of short songs is not a book.
        assert!(!long_enough(h(3), 60));
    }
}
