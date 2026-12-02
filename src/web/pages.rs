//! HTML pages of the review UI. Every page works as plain server-rendered forms; `app.js` only
//! swaps list pages in place (it rebuilds the same markup from `/api/...`).

use std::path::Path;

use super::api::{EntryList, ItemCard, ItemList, dir_href};
use super::util::{esc, rel, url_encode};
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

/// Which navigation tab is active.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    Review,
    Add,
}

pub fn layout(title: &str, nav: Nav, body: &str) -> String {
    let tab = |n: Nav, href: &str, label: &str| {
        let cur = if n == nav {
            " class=\"active\" aria-current=\"page\""
        } else {
            ""
        };
        format!("<a href=\"{href}\"{cur}>{label}</a>")
    };
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>{t} · afrs</title><link rel=\"stylesheet\" href=\"/style.css\">\
<script src=\"/app.js\" defer></script></head>\
<body><header class=\"top\"><div class=\"bar\"><a href=\"/\" class=\"brand\">afrs</a>\
<nav>{review}{add}</nav></div></header>\
<main>{body}</main></body></html>",
        t = esc(title),
        review = tab(Nav::Review, "/", "Review"),
        add = tab(Nav::Add, "/add", "Add item"),
    )
}

fn flash(msg: Option<&str>, class: &str) -> String {
    msg.filter(|m| !m.is_empty())
        .map(|m| format!("<p class=\"flash {class}\" role=\"status\">{}</p>", esc(m)))
        .unwrap_or_default()
}

/// Page numbers to show around `page`: `None` is a gap ("…").
pub fn page_numbers(page: usize, pages: usize) -> Vec<Option<usize>> {
    let mut out = Vec::new();
    for n in 1..=pages {
        if n == 1 || n == pages || n.abs_diff(page) <= 1 {
            out.push(Some(n));
        } else if out.last() != Some(&None) {
            out.push(None);
        }
    }
    out
}

/// "‹ Prev 1 … 4 5 6 … 9 Next ›", as plain links (`href(n)` is the URL of page `n`).
pub fn pager(page: usize, pages: usize, total: usize, href: impl Fn(usize) -> String) -> String {
    if pages <= 1 {
        return String::new();
    }
    let link = |n: usize, label: &str, class: &str| {
        format!(
            "<a href=\"{}\" data-page=\"{n}\" class=\"{class}\">{label}</a>",
            esc(&href(n))
        )
    };
    let mut b = String::from("<nav class=\"pager\" aria-label=\"Pages\">");
    if page > 1 {
        b.push_str(&link(page - 1, "‹ Prev", "step"));
    } else {
        b.push_str("<span class=\"step disabled\">‹ Prev</span>");
    }
    b.push_str("<span class=\"nums\">");
    for n in page_numbers(page, pages) {
        match n {
            Some(n) if n == page => b.push_str(&format!(
                "<span class=\"num current\" aria-current=\"page\">{n}</span>"
            )),
            Some(n) => b.push_str(&link(n, &n.to_string(), "num")),
            None => b.push_str("<span class=\"gap\">…</span>"),
        }
    }
    b.push_str("</span>");
    if page < pages {
        b.push_str(&link(page + 1, "Next ›", "step"));
    } else {
        b.push_str("<span class=\"step disabled\">Next ›</span>");
    }
    let first = (page - 1) * super::util::PER_PAGE + 1;
    let last = (first + super::util::PER_PAGE - 1).min(total);
    b.push_str(&format!(
        "<span class=\"range\">{first}–{last} of {total}</span></nav>"
    ));
    b
}

fn count_heading(total: usize) -> String {
    format!(
        "{total} item{} need{} attention",
        if total == 1 { "" } else { "s" },
        if total == 1 { "s" } else { "" },
    )
}

/// One review item as a card (`app.js` builds the same markup).
fn card(c: &ItemCard, page: usize) -> String {
    let id = c.id;
    let proposed = match &c.proposed {
        Some(p) => format!("<code title=\"{0}\">{0}</code>", esc(p)),
        None => "<span class=\"muted\">no guess</span>".into(),
    };
    let vars = if c.vars.is_empty() {
        "<span class=\"muted\">nothing</span>".to_string()
    } else {
        c.vars
            .iter()
            .map(|(k, v)| format!("<span class=\"var\"><b>{}</b>{}</span>", esc(k), esc(v)))
            .collect()
    };
    let files: String = c
        .files
        .iter()
        .map(|f| format!("<li><code>{}</code></li>", esc(f)))
        .collect();
    let n = c.files.len();
    let action = |what: &str, label: &str, class: &str, title: &str| {
        format!(
            "<form method=\"post\" action=\"/item/{id}/{what}\" class=\"inline\">\
<input type=\"hidden\" name=\"page\" value=\"{page}\">\
<button type=\"submit\" class=\"{class}\" title=\"{title}\">{label}</button></form>"
        )
    };
    format!(
        "<article class=\"card\"><div class=\"card-head\">\
<a class=\"card-title\" href=\"/item/{id}\" title=\"{src}\">{src}</a>\
<span class=\"ago\">{ago}</span></div>\
<div class=\"badges\"><span class=\"badge kind\">{kind}</span>\
<span class=\"badge tone-{tone}\">{reason}</span></div>\
<dl class=\"meta\"><dt>Would go to</dt><dd>{proposed}</dd>\
<dt>Identified</dt><dd class=\"vars-inline\">{vars}</dd></dl>\
<details class=\"files\"><summary>{n} source file{s}</summary><ul>{files}</ul></details>\
<div class=\"actions\"><a class=\"btn primary\" href=\"/item/{id}\">Fix</a>{retry}{dismiss}</div></article>",
        src = esc(&c.src),
        ago = esc(&c.ago),
        kind = esc(&c.kind),
        tone = c.tone,
        reason = esc(&c.reason),
        s = if n == 1 { "" } else { "s" },
        retry = action("retry", "Retry", "", "Run automatic identification again"),
        dismiss = if c.manual {
            action("dismiss", "Cancel", "danger", "Take it off this list")
        } else {
            action("dismiss", "Dismiss", "danger", "Leave these files alone")
        },
    )
}

/// `GET /`: one page of everything waiting for review.
pub fn queue(list: &ItemList, msg: Option<&str>) -> String {
    let mut body = flash(msg, "ok");
    if list.total == 0 {
        body.push_str(
            "<section class=\"empty\"><div class=\"empty-mark\">✓</div><h1>Nothing needs attention</h1>\
<p>Every download was identified automatically.</p>\
<p class=\"muted\">Something missing or wrongly matched? <a href=\"/add\">Add it by hand</a> with your own details.</p></section>",
        );
        return layout("Review", Nav::Review, &body);
    }
    body.push_str(&format!(
        "<div class=\"page-head\"><h1 id=\"count\">{}</h1>\
<p class=\"muted\">Fix the details, retry the automatic match, or dismiss what should be left alone.</p></div>\
<div id=\"list\" data-api=\"/api/items\"><div class=\"cards\">",
        count_heading(list.total)
    ));
    for c in &list.items {
        body.push_str(&card(c, list.page));
    }
    body.push_str("</div>");
    body.push_str(&pager(list.page, list.pages, list.total, |n| {
        format!("/?page={n}")
    }));
    body.push_str("</div>");
    layout("Review", Nav::Review, &body)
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
        "<p class=\"back\"><a href=\"/\">← All items</a></p>\
<div class=\"page-head\"><h1 class=\"path-title\">{}</h1>\
<div class=\"badges\"><span class=\"badge kind\">{}</span><span class=\"badge tone-{}\">{}</span></div></div>",
        esc(&rel(&item.unit, &item.watch_input)),
        item.kind,
        super::api::tone(&item.reason),
        esc(&item.reason.to_string())
    );
    b.push_str(&flash(error, "err"));
    b.push_str("<div class=\"split\"><div class=\"side\">");

    // Left: what we know, and the preview.
    b.push_str("<section class=\"panel\"><h2>Source</h2><dl class=\"meta\">");
    b.push_str(&format!(
        "<dt>Watch folder</dt><dd><code>{}</code></dd>",
        esc(&item.watch_input.display().to_string())
    ));
    if let Some(p) = &item.proposed {
        b.push_str(&format!(
            "<dt>Automatic guess</dt><dd><code>{}</code></dd>",
            esc(&p.display().to_string())
        ));
    }
    b.push_str("</dl>");
    b.push_str(&format!(
        "<details class=\"files\"{}><summary>{} source file{}</summary><ul>",
        if item.files.len() <= 3 { " open" } else { "" },
        item.files.len(),
        if item.files.len() == 1 { "" } else { "s" }
    ));
    for f in &item.files {
        b.push_str(&format!(
            "<li><code>{}</code></li>",
            esc(&f.path.display().to_string())
        ));
    }
    b.push_str("</ul></details></section>");

    if let Some(plan) = plan {
        b.push_str("<section class=\"panel plan\"><h2>Preview</h2>");
        match &plan.lookup {
            Some(Lookup::Matched) => {
                b.push_str("<p class=\"note ok\">Metadata lookup matched.</p>")
            }
            Some(Lookup::NoMatch) => b.push_str(
                "<p class=\"note warn\">Metadata lookup found no clear match; your values are used as they are.</p>",
            ),
            Some(Lookup::Failed(e)) => b.push_str(&format!(
                "<p class=\"note warn\">Metadata lookup failed: {}</p>",
                esc(e)
            )),
            Some(Lookup::NoProvider) => b.push_str(
                "<p class=\"note\">No metadata provider is configured for this kind.</p>",
            ),
            None => {}
        }
        b.push_str("<ul class=\"moves\">");
        for (src, dst) in &plan.moves {
            let dst = match output {
                Some(o) => rel(dst, o),
                None => dst.display().to_string(),
            };
            b.push_str(&format!(
                "<li><code class=\"src\">{}</code><span class=\"arrow\">↓</span><code class=\"dst\">{}</code></li>",
                esc(&rel(src, &item.watch_input)),
                esc(&dst)
            ));
        }
        b.push_str("</ul></section>");
    } else if manual && error.is_none() {
        b.push_str(&format!(
            "<section class=\"panel hint\"><p>Fill in the details yourself. For {kind} the default name uses {need}. \
Add any other variable (<code>year</code>, <code>series_index</code>, <code>narrator</code>, ...) in an empty row, \
then <b>Preview</b> and <b>Apply</b>.</p></section>",
            kind = fix.kind,
            need = needed_vars(fix.kind),
        ));
    }
    b.push_str("</div>");

    // Right: the fix form.
    b.push_str(&format!(
        "<form method=\"post\" action=\"/item/{id}/preview\" class=\"panel fix\"><h2>Fix</h2>\
<label class=\"field\"><span>Kind</span><select name=\"kind\">"
    ));
    for k in KINDS {
        let sel = if *k == fix.kind { " selected" } else { "" };
        b.push_str(&format!("<option value=\"{k}\"{sel}>{k}</option>"));
    }
    b.push_str("</select></label>");
    b.push_str("<div class=\"vars\"><div class=\"vars-head\"><span>Variable</span><span>Value</span></div>");
    let blank = (String::new(), String::new());
    for (k, v) in fix.vars.iter().chain(std::iter::repeat_n(&blank, 3)) {
        b.push_str(&format!(
            "<div class=\"vars-row\"><input name=\"k\" value=\"{}\" placeholder=\"e.g. title\" aria-label=\"Variable\">\
<input name=\"v\" value=\"{}\" aria-label=\"Value\"></div>",
            esc(k),
            esc(v)
        ));
    }
    b.push_str("</div>");
    b.push_str(&format!(
        "<label class=\"check\"><input type=\"checkbox\" name=\"lookup\"{}> Look up metadata with these values</label>",
        if fix.lookup { " checked" } else { "" }
    ));
    b.push_str(&format!(
        "<details class=\"advanced\"{open}><summary>Advanced</summary>\
<label class=\"field\"><span>Naming format for this item</span><input name=\"format\" value=\"{f}\" placeholder=\"watch default\"></label>\
<label class=\"field\"><span>Or exact destination, relative to the library{out}</span><input name=\"dest\" value=\"{d}\" placeholder=\"Movies/Title (2020)/Title (2020)\"></label>\
<p class=\"muted small\">A destination ending in <code>/</code> keeps the file name. It overrides the format.</p></details>",
        open = if fix.format.is_some() || fix.dest.is_some() { " open" } else { "" },
        f = esc(fix.format.as_deref().unwrap_or_default()),
        d = esc(fix.dest.as_deref().unwrap_or_default()),
        out = output
            .map(|o| format!(" (<code>{}</code>)", esc(&o.display().to_string())))
            .unwrap_or_default(),
    ));
    b.push_str(&format!(
        "<div class=\"actions\"><button type=\"submit\">Preview</button>\
<button type=\"submit\" class=\"primary\" formaction=\"/item/{id}/apply\">Apply</button>\
<span class=\"spacer\"></span>\
<button type=\"submit\" class=\"ghost\" formaction=\"/item/{id}/retry\" title=\"Run automatic identification again\">Retry automatic</button>\
{dismiss}</div></form></div>",
        dismiss = if manual {
            format!("<button type=\"submit\" class=\"danger\" formaction=\"/item/{id}/dismiss\" title=\"Take it off this list\">Cancel</button>")
        } else {
            format!("<button type=\"submit\" class=\"danger\" formaction=\"/item/{id}/dismiss\" title=\"Leave these files alone\">Dismiss</button>")
        }
    ));
    layout("Fix", Nav::Review, &b)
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

/// `GET /add`: the watch folders, or one page of a folder inside a watch input.
pub fn add(
    watches: &[(std::path::PathBuf, std::path::PathBuf, Kind)],
    list: Option<&EntryList>,
    error: Option<&str>,
) -> String {
    let mut b = String::from(
        "<div class=\"page-head\"><h1>Add an item by hand</h1>\
<p class=\"muted\">Pick a file or folder from a watch folder, then fill in its details (title, author, series, ...) \
yourself. It is placed like any other download, with its sidecars, journal entry and undo. \
A folder moves as one unit. To add something new, put it in a watch folder first.</p></div>",
    );
    b.push_str(&flash(error, "err"));
    match list {
        None => {
            b.push_str("<div class=\"watches\">");
            for (input, output, kind) in watches {
                b.push_str(&format!(
                    "<a class=\"card watch\" href=\"{href}\"><span class=\"badge kind\">{kind}</span>\
<code class=\"in\">{i}</code><span class=\"muted small\">→ library <code>{o}</code></span></a>",
                    href = esc(&dir_href(input)),
                    i = esc(&input.display().to_string()),
                    o = esc(&output.display().to_string()),
                ));
            }
            b.push_str("</div>");
        }
        Some(l) => {
            b.push_str(&format!(
                "<div class=\"crumbs\"><a href=\"{up}\" class=\"btn ghost\">↑ Up</a><code>{dir}</code></div>",
                up = esc(&l.up),
                dir = esc(&l.dir),
            ));
            if l.total == 0 {
                b.push_str("<p class=\"panel muted\">This folder is empty.</p>");
            } else {
                b.push_str(&format!(
                    "<div id=\"list\" data-api=\"/api/entries\" data-dir=\"{}\"><ul class=\"rows\">",
                    esc(&l.dir)
                ));
                for e in &l.entries {
                    let name = match &e.href {
                        Some(h) => format!("<a href=\"{}\">{}/</a>", esc(h), esc(&e.name)),
                        None => esc(&e.name),
                    };
                    let status = match &e.status {
                        Some(s) => format!("<span class=\"chip\" title=\"{0}\">{0}</span>", esc(s)),
                        None => "<span class=\"chip new\">new</span>".into(),
                    };
                    let status = if e.dir { String::new() } else { status };
                    b.push_str(&format!(
                        "<li class=\"row {cls}\"><span class=\"name\">{name}</span>{status}{form}</li>",
                        cls = if e.dir { "dir" } else { "file" },
                        form = import_form(&e.path, e.dir),
                    ));
                }
                b.push_str("</ul>");
                let dir = url_encode(&l.dir);
                b.push_str(&pager(l.page, l.pages, l.total, |n| {
                    format!("/add?dir={dir}&page={n}")
                }));
                b.push_str("</div>");
            }
        }
    }
    b.push_str(
        "<form method=\"post\" action=\"/add\" class=\"panel\"><h2>Or enter a path</h2>\
<label class=\"field\"><span>File or folder inside a watch folder</span><input name=\"path\" placeholder=\"/data/downloads/books/My Book.epub\"></label>\
<div class=\"actions\"><button type=\"submit\" class=\"primary\">Add</button></div></form>",
    );
    layout("Add item", Nav::Add, &b)
}

fn import_form(path: &str, dir: bool) -> String {
    format!(
        "<form method=\"post\" action=\"/add\" class=\"inline\">\
<input type=\"hidden\" name=\"path\" value=\"{}\"><button type=\"submit\" class=\"small\">{}</button></form>",
        esc(path),
        if dir { "Import folder" } else { "Import" }
    )
}

pub fn not_found() -> String {
    layout(
        "Not found",
        Nav::Review,
        "<section class=\"empty\"><h1>Not found</h1><p>That item is gone (already fixed or dismissed).</p>\
<p><a href=\"/\" class=\"btn\">Back to the list</a></p></section>",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(page_numbers(1, 1), [Some(1)]);
        assert_eq!(page_numbers(1, 3), [Some(1), Some(2), Some(3)]);
        assert_eq!(
            page_numbers(5, 9),
            [Some(1), None, Some(4), Some(5), Some(6), None, Some(9)]
        );
        assert_eq!(page_numbers(1, 9), [Some(1), Some(2), None, Some(9)]);
    }
}
