//! The paged lists of the review UI, as plain data: rendered to HTML by [`super::pages`] and
//! served as JSON (`/api/items`, `/api/entries`) for the in-page pager.
//!
//! Only the entries of the requested page are fully loaded: the review cards are built, and
//! files in the folder browser are fingerprinted and looked up, for that slice alone.

use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use super::util::{ago, paginate, rel, url_encode};
use crate::pipeline::Engine;
use crate::review::{HoldReason, ReviewItem};

/// One review item, everything the list shows about it.
#[derive(Debug, Serialize)]
pub struct ItemCard {
    pub id: u64,
    /// The unit, relative to its watch input.
    pub src: String,
    pub kind: String,
    /// Why it was held (full text).
    pub reason: String,
    /// Short tag for styling: `unidentified`, `no_match`, `lookup_failed`, `render`, `action`,
    /// `manual`.
    pub tone: &'static str,
    /// Added by hand (its dismiss button says "Cancel").
    pub manual: bool,
    /// Automatic guess of the destination, if any.
    pub proposed: Option<String>,
    /// Source files, relative to the watch input.
    pub files: Vec<String>,
    /// Variables as identified.
    pub vars: Vec<(String, String)>,
    pub ago: String,
}

impl ItemCard {
    fn new(it: &ReviewItem) -> Self {
        Self {
            id: it.id,
            src: rel(&it.unit, &it.watch_input),
            kind: it.kind.to_string(),
            reason: it.reason.to_string(),
            tone: tone(&it.reason),
            manual: it.reason == HoldReason::Manual,
            proposed: it.proposed.as_ref().map(|p| p.display().to_string()),
            files: it
                .files
                .iter()
                .map(|f| rel(&f.path, &it.watch_input))
                .collect(),
            vars: it
                .vars
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            ago: ago(it.ts),
        }
    }
}

/// Short tag of a hold reason, for styling.
pub fn tone(r: &HoldReason) -> &'static str {
    match r {
        HoldReason::Unidentified(_) => "unidentified",
        HoldReason::NoMatch => "no_match",
        HoldReason::LookupFailed(_) => "lookup_failed",
        HoldReason::Render(_) => "render",
        HoldReason::Action(_) => "action",
        HoldReason::Manual => "manual",
    }
}

/// One page of the review queue, newest first.
#[derive(Debug, Serialize)]
pub struct ItemList {
    pub page: usize,
    pub pages: usize,
    pub total: usize,
    pub items: Vec<ItemCard>,
}

pub fn item_list(items: &[ReviewItem], page: Option<&str>) -> ItemList {
    let p = paginate(items.len(), page);
    ItemList {
        page: p.page,
        pages: p.pages,
        total: p.total,
        items: items
            .iter()
            .rev()
            .skip(p.range.start)
            .take(p.range.len())
            .map(ItemCard::new)
            .collect(),
    }
}

/// One entry of the `/add` folder browser.
#[derive(Debug, Serialize)]
pub struct EntryRow {
    pub name: String,
    pub path: String,
    pub dir: bool,
    /// "placed at ...", "waiting for review: ...", "dismissed" (`None` = new).
    pub status: Option<String>,
    /// Link to browse into it (folders only).
    pub href: Option<String>,
}

/// One page of a folder inside a watch input.
#[derive(Debug, Serialize)]
pub struct EntryList {
    pub dir: String,
    /// Link one level up (the watch list, at a watch input).
    pub up: String,
    pub page: usize,
    pub pages: usize,
    pub total: usize,
    pub entries: Vec<EntryRow>,
}

/// Browse link for a folder.
pub fn dir_href(dir: &Path) -> String {
    format!("/add?dir={}", url_encode(&dir.display().to_string()))
}

/// Resolve `dir` to an existing folder inside a watch input: `(folder, watch input)`.
/// Anything else (outside the inputs, `..`, not a folder) is `None`.
pub fn resolve_dir(e: &Engine, dir: Option<&str>) -> Option<(PathBuf, PathBuf)> {
    let d = std::path::absolute(dir.map(str::trim).filter(|d| !d.is_empty())?).ok()?;
    if d.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    let input = e
        .watch_folders()
        .map(|(i, _, _)| i)
        .filter(|i| d.starts_with(i))
        .max_by_key(|i| i.components().count())?
        .to_path_buf();
    std::fs::symlink_metadata(&d)
        .ok()
        .filter(|m| m.is_dir())
        .map(|_| (d, input))
}

/// One page of `dir` (inside watch input `input`): folders first, then files, by name.
pub fn entry_list(e: &Engine, dir: &Path, input: &Path, page: Option<&str>) -> EntryList {
    // Cheap pass over the whole folder: names and types only.
    let mut all: Vec<(PathBuf, String, bool)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|ent| {
                    let name = ent.file_name().to_string_lossy().into_owned();
                    let t = ent.file_type().ok()?;
                    (!name.starts_with('.') && (t.is_dir() || t.is_file()))
                        .then(|| (ent.path(), name, t.is_dir()))
                })
                .collect()
        })
        .unwrap_or_default();
    all.sort_by(|a, b| (!a.2, &a.1).cmp(&(!b.2, &b.1)));
    let p = paginate(all.len(), page);
    // Full load (fingerprint, journal, review queue) for this page only.
    let entries = all
        .drain(p.range.clone())
        .map(|(path, name, is_dir)| EntryRow {
            status: if is_dir { None } else { file_status(e, &path) },
            href: is_dir.then(|| dir_href(&path)),
            path: path.display().to_string(),
            name,
            dir: is_dir,
        })
        .collect();
    let up = if dir == input {
        "/add".to_string()
    } else {
        dir_href(dir.parent().unwrap_or(input))
    };
    EntryList {
        dir: dir.display().to_string(),
        up,
        page: p.page,
        pages: p.pages,
        total: p.total,
        entries,
    }
}

fn file_status(e: &Engine, p: &Path) -> Option<String> {
    let fp = crate::journal::fingerprint(p)?;
    if let Some(prev) = e.journal().already_processed(p, fp) {
        return Some(format!("placed at {}", prev.dst.display()));
    }
    let review = e.review();
    if let Some(item) = review.held(p, fp) {
        return Some(format!("waiting for review: {}", item.reason));
    }
    if review.is_dismissed(p, fp) {
        return Some("dismissed".into());
    }
    None
}

/// One undoable batch of the journal (a main file plus its extras, or one audiobook folder).
#[derive(Debug, Serialize)]
pub struct HistoryBatch {
    pub batch: u64,
    /// The first destination, relative to its library.
    pub title: String,
    pub action: String,
    pub ago: String,
    /// `(source, destination)` of every operation, destination relative to its library.
    pub moves: Vec<(String, String)>,
}

/// One page of the journal, newest batch first.
#[derive(Debug, Serialize)]
pub struct HistoryList {
    pub page: usize,
    pub pages: usize,
    pub total: usize,
    pub batches: Vec<HistoryBatch>,
}

pub fn history_list(entries: &[crate::journal::Entry], page: Option<&str>) -> HistoryList {
    let mut batches: Vec<&[crate::journal::Entry]> =
        entries.chunk_by(|a, b| a.batch == b.batch).collect();
    batches.reverse();
    let p = paginate(batches.len(), page);
    HistoryList {
        page: p.page,
        pages: p.pages,
        total: p.total,
        batches: batches[p.range.clone()]
            .iter()
            .map(|ops| {
                let first = &ops[0];
                HistoryBatch {
                    batch: first.batch,
                    title: rel(&first.dst, &first.root),
                    action: first.action.to_string(),
                    ago: ago(first.ts),
                    moves: ops
                        .iter()
                        .map(|e| (e.src.display().to_string(), rel(&e.dst, &e.root)))
                        .collect(),
                }
            })
            .collect(),
    }
}
