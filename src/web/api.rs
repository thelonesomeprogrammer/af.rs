//! The paged lists of the review UI, as plain data: rendered to HTML by [`super::pages`] and
//! served as JSON (`/api/items`, `/api/entries`) for the in-page pager.
//!
//! Only the entries of the requested page are fully loaded: the review cards are built, and
//! files in the folder browser are fingerprinted and looked up, for that slice alone.

use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use super::util::{ago, matches, paginate, rel, search_terms, url_encode};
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
    /// The search it is filtered by ("" = none).
    pub q: String,
    pub page: usize,
    pub pages: usize,
    pub total: usize,
    pub items: Vec<ItemCard>,
}

/// Does review item `it` match the search `terms`?
fn item_matches(it: &ReviewItem, terms: &[String]) -> bool {
    if terms.is_empty() {
        return true;
    }
    let mut fields = vec![
        rel(&it.unit, &it.watch_input),
        it.kind.to_string(),
        it.reason.to_string(),
    ];
    fields.extend(it.proposed.as_ref().map(|p| p.display().to_string()));
    fields.extend(it.vars.values().cloned());
    fields.extend(it.files.iter().map(|f| rel(&f.path, &it.watch_input)));
    matches(terms, &fields)
}

pub fn item_list(items: &[ReviewItem], page: Option<&str>, q: Option<&str>) -> ItemList {
    let terms = search_terms(q);
    let found: Vec<&ReviewItem> = items
        .iter()
        .rev()
        .filter(|it| item_matches(it, &terms))
        .collect();
    let p = paginate(found.len(), page);
    ItemList {
        q: q.unwrap_or_default().trim().to_string(),
        page: p.page,
        pages: p.pages,
        total: p.total,
        items: found[p.range.clone()]
            .iter()
            .map(|it| ItemCard::new(it))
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
    /// Placed before (importing it again replaces that placement).
    pub placed: bool,
    /// Link to browse into it (folders only).
    pub href: Option<String>,
}

/// One page of a folder inside a watch input.
#[derive(Debug, Serialize)]
pub struct EntryList {
    pub dir: String,
    /// The search it is filtered by ("" = none).
    pub q: String,
    /// Only entries holding a file that is not placed.
    pub unplaced: bool,
    /// Link one level up (the watch list, at a watch input).
    pub up: String,
    pub page: usize,
    pub pages: usize,
    pub total: usize,
    pub entries: Vec<EntryRow>,
}

/// Browse link for a folder.
pub fn dir_href(dir: &Path) -> String {
    browse_href(dir, false)
}

/// Browse link for a folder, keeping the "not placed only" filter.
pub fn browse_href(dir: &Path, unplaced: bool) -> String {
    format!(
        "/add?dir={}{}",
        url_encode(&dir.display().to_string()),
        if unplaced { "&unplaced=1" } else { "" }
    )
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
/// `q` filters by name; `unplaced` keeps only files that are not placed and folders that
/// hold such a file (this one walks the folders, so it is only done when asked).
pub fn entry_list(
    e: &Engine,
    dir: &Path,
    input: &Path,
    page: Option<&str>,
    q: Option<&str>,
    unplaced: bool,
) -> EntryList {
    let terms = search_terms(q);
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
    all.retain(|(_, name, _)| matches(&terms, &[name]));
    if unplaced {
        all.retain(|(path, _, _)| e.holds_unplaced(path));
    }
    all.sort_by(|a, b| (!a.2, &a.1).cmp(&(!b.2, &b.1)));
    let p = paginate(all.len(), page);
    // Full load (fingerprint, journal, review queue) for this page only.
    let entries = all
        .drain(p.range.clone())
        .map(|(path, name, is_dir)| {
            let (status, placed) = if is_dir {
                (None, false)
            } else {
                file_status(e, &path)
            };
            EntryRow {
                status,
                placed,
                href: is_dir.then(|| browse_href(&path, unplaced)),
                path: path.display().to_string(),
                name,
                dir: is_dir,
            }
        })
        .collect();
    let up = if dir == input {
        "/add".to_string()
    } else {
        browse_href(dir.parent().unwrap_or(input), unplaced)
    };
    EntryList {
        dir: dir.display().to_string(),
        q: q.unwrap_or_default().trim().to_string(),
        unplaced,
        up,
        page: p.page,
        pages: p.pages,
        total: p.total,
        entries,
    }
}

/// The status text of a file, and whether it is placed.
fn file_status(e: &Engine, p: &Path) -> (Option<String>, bool) {
    let Some(fp) = crate::journal::fingerprint(p) else {
        return (None, false);
    };
    if let Some(prev) = e.journal().already_processed(p, fp) {
        return (Some(format!("placed at {}", prev.dst.display())), true);
    }
    let review = e.review();
    if let Some(item) = review.held(p, fp) {
        return (Some(format!("waiting for review: {}", item.reason)), false);
    }
    if review.is_dismissed(p, fp) {
        return (Some("dismissed".into()), false);
    }
    (None, false)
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
    /// The search it is filtered by ("" = none).
    pub q: String,
    pub page: usize,
    pub pages: usize,
    pub total: usize,
    pub batches: Vec<HistoryBatch>,
}

pub fn history_list(
    entries: &[crate::journal::Entry],
    page: Option<&str>,
    q: Option<&str>,
) -> HistoryList {
    let terms = search_terms(q);
    let mut batches: Vec<&[crate::journal::Entry]> = entries
        .chunk_by(|a, b| a.batch == b.batch)
        .filter(|ops| {
            terms.is_empty() || {
                let mut fields = vec![ops[0].action.to_string()];
                for e in *ops {
                    fields.push(e.src.display().to_string());
                    fields.push(rel(&e.dst, &e.root));
                }
                matches(&terms, &fields)
            }
        })
        .collect();
    batches.reverse();
    let p = paginate(batches.len(), page);
    HistoryList {
        q: q.unwrap_or_default().trim().to_string(),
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
