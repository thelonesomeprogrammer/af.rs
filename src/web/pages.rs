//! HTML pages of the review UI: plain server-rendered forms, no JavaScript.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::util::esc;
use crate::config::Kind;
use crate::meta::Lookup;
use crate::pipeline::{Fix, Plan};
use crate::review::{HoldReason, ReviewItem};

const KINDS: &[Kind] = &[
    Kind::Tv,
    Kind::Movie,
    Kind::Ebook,
    Kind::Audiobook,
    Kind::Generic,
];

pub fn layout(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>{t} · afrs</title><link rel=\"stylesheet\" href=\"/style.css\"></head>\
<body><header><a href=\"/\" class=\"brand\">afrs</a><span>review</span>\
<span class=\"spacer\"></span><a href=\"/add\">+ Add item</a></header>\
<main>{body}</main></body></html>",
        t = esc(title)
    )
}

fn ago(ts: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let d = now.saturating_sub(ts);
    match d {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", d / 60),
        3600..86400 => format!("{} h ago", d / 3600),
        _ => format!("{} days ago", d / 86400),
    }
}

fn rel(p: &Path, base: &Path) -> String {
    p.strip_prefix(base).unwrap_or(p).display().to_string()
}

fn flash(msg: Option<&str>, class: &str) -> String {
    msg.filter(|m| !m.is_empty())
        .map(|m| format!("<p class=\"flash {class}\">{}</p>", esc(m)))
        .unwrap_or_default()
}

/// `GET /`: everything waiting for review.
pub fn queue(items: &[ReviewItem], msg: Option<&str>) -> String {
    let mut body = flash(msg, "ok");
    if items.is_empty() {
        body.push_str(
            "<section class=\"empty\"><h1>Nothing needs attention</h1>\
<p>Every download was identified automatically.</p>\
<p class=\"muted\">Something missing or wrongly matched? <a href=\"/add\">Add it by hand</a> with your own details.</p></section>",
        );
        return layout("Review", &body);
    }
    body.push_str(&format!(
        "<h1>{} item{} need{} attention</h1>\
<table><thead><tr><th>Source</th><th>Kind</th><th>Problem</th><th>Would go to</th><th>Held</th></tr></thead><tbody>",
        items.len(),
        if items.len() == 1 { "" } else { "s" },
        if items.len() == 1 { "s" } else { "" },
    ));
    for it in items.iter().rev() {
        let files = if it.files.len() > 1 {
            format!(" <span class=\"muted\">({} files)</span>", it.files.len())
        } else {
            String::new()
        };
        let proposed = it
            .proposed
            .as_deref()
            .map(|p| format!("<code>{}</code>", esc(&p.display().to_string())))
            .unwrap_or_else(|| "<span class=\"muted\">—</span>".into());
        body.push_str(&format!(
            "<tr><td><a href=\"/item/{id}\">{src}</a>{files}</td><td>{kind}</td>\
<td>{reason}</td><td>{proposed}</td><td class=\"muted\">{ago}</td></tr>",
            id = it.id,
            src = esc(&rel(&it.unit, &it.watch_input)),
            kind = it.kind,
            reason = esc(&it.reason.to_string()),
            ago = ago(it.ts),
        ));
    }
    body.push_str("</tbody></table>");
    layout("Review", &body)
}

/// The form values for an item that has not been edited yet.
pub fn initial_fix(item: &ReviewItem) -> Fix {
    Fix {
        kind: item.kind,
        vars: item
            .vars
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        format: None,
        dest: None,
        lookup: false,
    }
}

/// `GET /item/{id}` and the result of a preview: the fix form.
pub fn item(
    item: &ReviewItem,
    output: Option<&Path>,
    fix: &Fix,
    plan: Option<&Plan>,
    error: Option<&str>,
) -> String {
    let id = item.id;
    let manual = item.reason == HoldReason::Manual;
    let mut b = format!(
        "<p><a href=\"/\">← all items</a></p><h1>{}</h1><p class=\"reason\">{}</p>",
        esc(&rel(&item.unit, &item.watch_input)),
        esc(&item.reason.to_string())
    );
    b.push_str("<details><summary>Source files</summary><ul class=\"files\">");
    for f in &item.files {
        b.push_str(&format!(
            "<li><code>{}</code></li>",
            esc(&f.path.display().to_string())
        ));
    }
    b.push_str("</ul></details>");
    if let Some(p) = &item.proposed {
        b.push_str(&format!(
            "<p>Automatic guess: <code>{}</code></p>",
            esc(&p.display().to_string())
        ));
    }

    if manual && plan.is_none() && error.is_none() {
        b.push_str(&format!(
            "<p class=\"muted\">Fill in the details yourself. For {kind} the default name uses {need}. \
Add any other variable (<code>year</code>, <code>series_index</code>, <code>narrator</code>, ...) in an empty row, \
then <b>Preview</b> and <b>Apply</b>.</p>",
            kind = fix.kind,
            need = needed_vars(fix.kind),
        ));
    }
    b.push_str(&flash(error, "err"));
    if let Some(plan) = plan {
        b.push_str("<section class=\"plan\"><h2>Preview</h2>");
        match &plan.lookup {
            Some(Lookup::Matched) => b.push_str("<p class=\"ok\">Metadata lookup matched.</p>"),
            Some(Lookup::NoMatch) => {
                b.push_str("<p class=\"warn\">Metadata lookup found no clear match; your values are used as they are.</p>")
            }
            Some(Lookup::Failed(e)) => b.push_str(&format!(
                "<p class=\"warn\">Metadata lookup failed: {}</p>",
                esc(e)
            )),
            Some(Lookup::NoProvider) => {
                b.push_str("<p class=\"muted\">No metadata provider is configured for this kind.</p>")
            }
            None => {}
        }
        b.push_str("<ul class=\"moves\">");
        for (src, dst) in &plan.moves {
            let dst = match output {
                Some(o) => rel(dst, o),
                None => dst.display().to_string(),
            };
            b.push_str(&format!(
                "<li><code>{}</code> → <code class=\"dst\">{}</code></li>",
                esc(&rel(src, &item.watch_input)),
                esc(&dst)
            ));
        }
        b.push_str("</ul></section>");
    }

    b.push_str(&format!(
        "<form method=\"post\" action=\"/item/{id}/preview\"><h2>Fix</h2><label>Kind <select name=\"kind\">"
    ));
    for k in KINDS {
        let sel = if *k == fix.kind { " selected" } else { "" };
        b.push_str(&format!("<option value=\"{k}\"{sel}>{k}</option>"));
    }
    b.push_str("</select></label>");
    b.push_str(
        "<table class=\"vars\"><thead><tr><th>Variable</th><th>Value</th></tr></thead><tbody>",
    );
    let blank = (String::new(), String::new());
    for (k, v) in fix.vars.iter().chain(std::iter::repeat_n(&blank, 3)) {
        b.push_str(&format!(
            "<tr><td><input name=\"k\" value=\"{}\" placeholder=\"e.g. title\"></td>\
<td><input name=\"v\" value=\"{}\"></td></tr>",
            esc(k),
            esc(v)
        ));
    }
    b.push_str("</tbody></table>");
    b.push_str(&format!(
        "<label><input type=\"checkbox\" name=\"lookup\"{}> Look up metadata with these values</label>",
        if fix.lookup { " checked" } else { "" }
    ));
    b.push_str(&format!(
        "<details{open}><summary>Advanced</summary>\
<label>Naming format for this item <input name=\"format\" value=\"{f}\" placeholder=\"watch default\"></label>\
<label>Or exact destination, relative to the library{out} <input name=\"dest\" value=\"{d}\" placeholder=\"Movies/Title (2020)/Title (2020)\"></label>\
<p class=\"muted\">A destination ending in <code>/</code> keeps the file name. It overrides the format.</p></details>",
        open = if fix.format.is_some() || fix.dest.is_some() { " open" } else { "" },
        f = esc(fix.format.as_deref().unwrap_or_default()),
        d = esc(fix.dest.as_deref().unwrap_or_default()),
        out = output
            .map(|o| format!(" (<code>{}</code>)", esc(&o.display().to_string())))
            .unwrap_or_default(),
    ));
    b.push_str(&format!(
        "<div class=\"buttons\"><button type=\"submit\">Preview</button>\
<button type=\"submit\" class=\"primary\" formaction=\"/item/{id}/apply\">Apply</button>\
<span class=\"spacer\"></span>\
<button type=\"submit\" formaction=\"/item/{id}/retry\" title=\"Run automatic identification again\">Retry automatic</button>\
{dismiss}</div></form>",
        dismiss = if manual {
            format!("<button type=\"submit\" class=\"danger\" formaction=\"/item/{id}/dismiss\" title=\"Take it off this list\">Cancel</button>")
        } else {
            format!("<button type=\"submit\" class=\"danger\" formaction=\"/item/{id}/dismiss\" title=\"Leave these files alone\">Dismiss</button>")
        }
    ));
    layout("Fix", &b)
}

/// The variables the default format of `kind` needs (shown as a hint).
fn needed_vars(kind: Kind) -> &'static str {
    match kind {
        Kind::Tv => {
            "<code>show</code>, <code>season</code>, <code>episode</code> (optional <code>year</code>, <code>episode_title</code>)"
        }
        Kind::Movie => "<code>title</code> (optional <code>year</code>, <code>part</code>)",
        Kind::Ebook => "<code>author</code>, <code>title</code> (optional <code>series</code>)",
        Kind::Audiobook => {
            "<code>author</code>, <code>title</code> (optional <code>series</code>, <code>series_index</code>)"
        }
        Kind::Auto | Kind::Generic => "<code>original_name</code>",
    }
}

/// One entry of the `/add` folder browser.
pub struct Entry {
    pub path: std::path::PathBuf,
    pub name: String,
    pub dir: bool,
    /// "placed", "waiting for review", ... (`None` = new).
    pub status: Option<String>,
}

/// `GET /add`: the watch folders, or the content of one folder inside a watch input.
pub fn add(
    watches: &[(std::path::PathBuf, std::path::PathBuf, Kind)],
    dir: Option<(&Path, &Path)>,
    entries: &[Entry],
    error: Option<&str>,
) -> String {
    let mut b = String::from(
        "<p><a href=\"/\">← all items</a></p><h1>Add an item by hand</h1>\
<p class=\"muted\">Pick a file or folder from a watch folder, then fill in its details (title, author, series, ...) \
yourself. It is placed like any other download, with its sidecars, journal entry and undo. \
A folder moves as one unit. To add something new, put it in a watch folder first.</p>",
    );
    b.push_str(&flash(error, "err"));
    let import_form = |p: &Path, label: &str| {
        format!(
            "<form method=\"post\" action=\"/add\" class=\"inline\">\
<input type=\"hidden\" name=\"path\" value=\"{}\"><button type=\"submit\">{label}</button></form>",
            esc(&p.display().to_string())
        )
    };
    match dir {
        None => {
            b.push_str("<table><thead><tr><th>Watch folder</th><th>Kind</th><th>Library</th></tr></thead><tbody>");
            for (input, output, kind) in watches {
                b.push_str(&format!(
                    "<tr><td><a href=\"/add?dir={q}\"><code>{i}</code></a></td><td>{kind}</td><td><code>{o}</code></td></tr>",
                    q = super::util::url_encode(&input.display().to_string()),
                    i = esc(&input.display().to_string()),
                    o = esc(&output.display().to_string()),
                ));
            }
            b.push_str("</tbody></table>");
        }
        Some((dir, input)) => {
            b.push_str(&format!(
                "<h2><code>{}</code></h2>",
                esc(&dir.display().to_string())
            ));
            let up = if dir == input {
                "/add".to_string()
            } else {
                format!(
                    "/add?dir={}",
                    super::util::url_encode(&dir.parent().unwrap_or(input).display().to_string())
                )
            };
            b.push_str(&format!("<p><a href=\"{}\">↑ up</a></p>", esc(&up)));
            if entries.is_empty() {
                b.push_str("<p class=\"muted\">This folder is empty.</p>");
            } else {
                b.push_str(
                    "<table><thead><tr><th>Name</th><th>Status</th><th></th></tr></thead><tbody>",
                );
                for e in entries {
                    let name = if e.dir {
                        format!(
                            "<a href=\"/add?dir={}\">{}/</a>",
                            super::util::url_encode(&e.path.display().to_string()),
                            esc(&e.name)
                        )
                    } else {
                        esc(&e.name)
                    };
                    let status = match &e.status {
                        Some(s) => format!("<span class=\"muted\">{}</span>", esc(s)),
                        None => String::new(),
                    };
                    let label = if e.dir { "Import folder" } else { "Import" };
                    b.push_str(&format!(
                        "<tr><td>{name}</td><td>{status}</td><td class=\"right\">{}</td></tr>",
                        import_form(&e.path, label)
                    ));
                }
                b.push_str("</tbody></table>");
            }
        }
    }
    b.push_str(
        "<form method=\"post\" action=\"/add\"><h2>Or enter a path</h2>\
<label>File or folder inside a watch folder <input name=\"path\" class=\"wide\" placeholder=\"/data/downloads/books/My Book.epub\"></label>\
<div class=\"buttons\"><button type=\"submit\" class=\"primary\">Add</button></div></form>",
    );
    layout("Add item", &b)
}

pub fn not_found() -> String {
    layout(
        "Not found",
        "<h1>Not found</h1><p>That item is gone (already fixed or dismissed). <a href=\"/\">Back to the list</a>.</p>",
    )
}
