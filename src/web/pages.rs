//! HTML pages of the review UI, rendered on the server with [Maud](https://maud.lambda.xyz)
//! (compile-time templates, every value escaped). Every page works as plain forms; `app.js`
//! only swaps list pages in place (it rebuilds the same markup from `/api/...`).

use std::path::{Path, PathBuf};

use maud::{DOCTYPE, Markup, html};

use super::api::{EntryList, HistoryBatch, HistoryList, ItemCard, ItemList, dir_href};
use super::util::{PER_PAGE, rel, url_encode};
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
    History,
}

pub fn layout(title: &str, nav: Nav, body: Markup) -> Markup {
    let tab = |n: Nav, href: &str, label: &str| {
        html! {
            a href=(href) class=[(n == nav).then_some("active")]
                aria-current=[(n == nav).then_some("page")] { (label) }
        }
    };
    html! {
        (DOCTYPE)
        html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { (title) " · afrs" }
                link rel="stylesheet" href=(super::asset_url("style.css"));
                script src=(super::asset_url("app.js")) defer {}
            }
            body {
                header.top {
                    div.bar {
                        a.brand href="/" { "afrs" }
                        nav {
                            (tab(Nav::Review, "/", "Review"))
                            (tab(Nav::Add, "/add", "Add item"))
                            (tab(Nav::History, "/history", "History"))
                        }
                    }
                }
                main { (body) }
            }
        }
    }
}

fn flash(msg: Option<&str>, class: &str) -> Markup {
    html! {
        @if let Some(m) = msg.filter(|m| !m.is_empty()) {
            p class={ "flash " (class) } role="status" { (m) }
        }
    }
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
pub fn pager(page: usize, pages: usize, total: usize, href: impl Fn(usize) -> String) -> Markup {
    if pages <= 1 {
        return html! {};
    }
    let first = (page - 1) * PER_PAGE + 1;
    let last = (first + PER_PAGE - 1).min(total);
    html! {
        nav.pager aria-label="Pages" {
            @if page > 1 {
                a.step href=(href(page - 1)) data-page=(page - 1) { "‹ Prev" }
            } @else {
                span.step.disabled { "‹ Prev" }
            }
            span.nums {
                @for n in page_numbers(page, pages) {
                    @match n {
                        Some(n) if n == page => span.num.current aria-current="page" { (n) },
                        Some(n) => a.num href=(href(n)) data-page=(n) { (n) },
                        None => span.gap { "…" },
                    }
                }
            }
            @if page < pages {
                a.step href=(href(page + 1)) data-page=(page + 1) { "Next ›" }
            } @else {
                span.step.disabled { "Next ›" }
            }
            span.range { (first) "–" (last) " of " (total) }
        }
    }
}

/// `&q=...` for a pager link of a filtered list (empty without a search).
fn q_param(q: &str) -> String {
    if q.is_empty() {
        String::new()
    } else {
        format!("&q={}", url_encode(q))
    }
}

/// The search form above a list: a plain GET form (`app.js` filters as you type).
/// `hidden` are extra fields to keep (the folder being browsed); `unplaced` adds the
/// "Not placed only" checkbox, with its current state.
fn search_bar(
    action: &str,
    q: &str,
    placeholder: &str,
    hidden: &[(&str, &str)],
    unplaced: Option<bool>,
) -> Markup {
    let filtered = !q.is_empty() || unplaced == Some(true);
    let clear = match hidden {
        [] => action.to_string(),
        _ => format!(
            "{action}?{}",
            hidden
                .iter()
                .map(|(k, v)| format!("{k}={}", url_encode(v)))
                .collect::<Vec<_>>()
                .join("&")
        ),
    };
    html! {
        form.search #search method="get" action=(action) role="search" {
            @for (k, v) in hidden {
                input type="hidden" name=(k) value=(v);
            }
            input type="search" name="q" value=(q) placeholder=(placeholder)
                aria-label="Search" autocomplete="off";
            @if let Some(on) = unplaced {
                label.check {
                    input type="checkbox" name="unplaced" value="1" checked[on];
                    " Not placed only"
                }
            }
            button type="submit" { "Search" }
            @if filtered {
                a.btn.ghost.clear href=(clear) { "Clear" }
            }
        }
    }
}

fn no_matches(q: &str) -> Markup {
    html! {
        p.panel.muted.no-matches {
            @if q.is_empty() { "Nothing matches this filter." }
            @else { "No matches for “" (q) "”." }
        }
    }
}

fn count_heading(total: usize, q: &str) -> String {
    if !q.is_empty() {
        return format!("{total} matching item{}", plural(total));
    }
    format!(
        "{total} item{} need{} attention",
        if total == 1 { "" } else { "s" },
        if total == 1 { "s" } else { "" },
    )
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// One review item as a card (`app.js` builds the same markup).
fn card(c: &ItemCard, page: usize, q: &str) -> Markup {
    let id = c.id;
    let action = |what: &str, label: &str, class: &str, title: &str| {
        html! {
            form.inline method="post" action={ "/item/" (id) "/" (what) } {
                input type="hidden" name="page" value=(page);
                @if !q.is_empty() { input type="hidden" name="q" value=(q); }
                button type="submit" class=(class) title=(title) { (label) }
            }
        }
    };
    html! {
        article.card {
            div.card-head {
                a.card-title href={ "/item/" (id) } title=(c.src) { (c.src) }
                span.ago { (c.ago) }
            }
            div.badges {
                span.badge.kind { (c.kind) }
                span class={ "badge tone-" (c.tone) } { (c.reason) }
            }
            dl.meta {
                dt { "Would go to" }
                dd {
                    @match &c.proposed {
                        Some(p) => code title=(p) { (p) },
                        None => span.muted { "no guess" },
                    }
                }
                dt { "Identified" }
                dd.vars-inline {
                    @if c.vars.is_empty() {
                        span.muted { "nothing" }
                    }
                    @for (k, v) in &c.vars {
                        span.var { b { (k) } (v) }
                    }
                }
            }
            details.files {
                summary { (c.files.len()) " source file" (plural(c.files.len())) }
                ul { @for f in &c.files { li { code { (f) } } } }
            }
            div.actions {
                a.btn.primary href={ "/item/" (id) } { "Fix" }
                (action("retry", "Retry", "", "Run automatic identification again"))
                @if c.manual {
                    (action("dismiss", "Cancel", "danger", "Take it off this list"))
                } @else {
                    (action("dismiss", "Dismiss", "danger", "Leave these files alone"))
                }
            }
        }
    }
}

/// `GET /`: one page of everything waiting for review.
pub fn queue(list: &ItemList, msg: Option<&str>) -> Markup {
    let body = html! {
        (flash(msg, "ok"))
        @if list.total == 0 && list.q.is_empty() {
            section.empty {
                div.empty-mark { "✓" }
                h1 { "Nothing needs attention" }
                p { "Every download was identified automatically." }
                p.muted {
                    "Something missing or wrongly matched? "
                    a href="/add" { "Add it by hand" }
                    " with your own details."
                }
            }
        } @else {
            div.page-head {
                h1 #count { (count_heading(list.total, &list.q)) }
                p.muted { "Fix the details, retry the automatic match, or dismiss what should be left alone." }
            }
            (search_bar("/", &list.q, "Search name, kind, reason, details…", &[], None))
            div #list data-api="/api/items" data-q=(list.q) {
                @if list.total == 0 {
                    (no_matches(&list.q))
                } @else {
                    div.cards { @for c in &list.items { (card(c, list.page, &list.q)) } }
                }
                @let q = q_param(&list.q);
                (pager(list.page, list.pages, list.total, |n| format!("/?page={n}{q}")))
            }
        }
    };
    layout("Review", Nav::Review, body)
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
    previous: &[PathBuf],
    fix: &Fix,
    plan: Option<&Plan>,
    error: Option<&str>,
) -> Markup {
    let id = item.id;
    let manual = item.reason == HoldReason::Manual;
    let n = item.files.len();
    let blank = (String::new(), String::new());
    let body = html! {
        p.back { a href="/" { "← All items" } }
        div.page-head {
            h1.path-title { (rel(&item.unit, &item.watch_input)) }
            div.badges {
                span.badge.kind { (item.kind) }
                span class={ "badge tone-" (super::api::tone(&item.reason)) } { (item.reason) }
            }
        }
        (flash(error, "err"))
        div.split {
            div.side {
                // Left: what we know, and the preview.
                section.panel {
                    h2 { "Source" }
                    dl.meta {
                        dt { "Watch folder" }
                        dd { code { (item.watch_input.display()) } }
                        @if let Some(p) = &item.proposed {
                            dt { "Automatic guess" }
                            dd { code { (p.display()) } }
                        }
                    }
                    details.files open[n <= 3] {
                        summary { (n) " source file" (plural(n)) }
                        ul { @for f in &item.files { li { code { (f.path.display()) } } } }
                    }
                    @if !previous.is_empty() {
                        div.note.warn.replaces {
                            "Already placed at "
                            @for (i, p) in previous.iter().enumerate() {
                                @if i > 0 { ", " }
                                code {
                                    @match output {
                                        Some(o) => (rel(p, o)),
                                        None => (p.display()),
                                    }
                                }
                            }
                            ". " b { "Apply" } " replaces that placement: it is undone first."
                        }
                    }
                }
                @if let Some(plan) = plan {
                    section.panel.plan {
                        h2 { "Preview" }
                        @match &plan.lookup {
                            Some(Lookup::Matched) => p.note.ok { "Metadata lookup matched." },
                            Some(Lookup::NoMatch) => p.note.warn {
                                "Metadata lookup found no clear match; your values are used as they are."
                            },
                            Some(Lookup::Failed(e)) => p.note.warn { "Metadata lookup failed: " (e) },
                            Some(Lookup::NoProvider) => p.note {
                                "No metadata provider is configured for this kind."
                            },
                            None => {},
                        }
                        ul.moves {
                            @for (src, dst) in &plan.moves {
                                li {
                                    code.src { (rel(src, &item.watch_input)) }
                                    span.arrow { "↓" }
                                    code.dst {
                                        @match output {
                                            Some(o) => (rel(dst, o)),
                                            None => (dst.display()),
                                        }
                                    }
                                }
                            }
                        }
                    }
                } @else if manual && error.is_none() {
                    section.panel.hint {
                        p {
                            "Fill in the details yourself. For " (fix.kind) " the default name uses "
                            (needed_vars(fix.kind))
                            ". Add any other variable (" code { "year" } ", " code { "series_index" }
                            ", " code { "narrator" } ", ...) in an empty row, then "
                            b { "Preview" } " and " b { "Apply" } "."
                        }
                    }
                }
            }

            // Right: the fix form.
            form.panel.fix method="post" action={ "/item/" (id) "/preview" } {
                h2 { "Fix" }
                label.field {
                    span { "Kind" }
                    select name="kind" {
                        @for k in KINDS {
                            option value=(k) selected[*k == fix.kind] { (k) }
                        }
                    }
                }
                div.vars {
                    div.vars-head { span { "Variable" } span { "Value" } }
                    @for (k, v) in fix.vars.iter().chain(std::iter::repeat_n(&blank, 3)) {
                        div.vars-row {
                            input name="k" value=(k) placeholder="e.g. title" aria-label="Variable";
                            input name="v" value=(v) aria-label="Value";
                        }
                    }
                }
                label.check {
                    input type="checkbox" name="lookup" checked[fix.lookup];
                    " Look up metadata with these values"
                }
                details.advanced open[fix.format.is_some() || fix.dest.is_some()] {
                    summary { "Advanced" }
                    label.field {
                        span { "Naming format for this item" }
                        input name="format" value=(fix.format.as_deref().unwrap_or_default())
                            placeholder="watch default";
                    }
                    label.field {
                        span {
                            "Or exact destination, relative to the library"
                            @if let Some(o) = output { " (" code { (o.display()) } ")" }
                        }
                        input name="dest" value=(fix.dest.as_deref().unwrap_or_default())
                            placeholder="Movies/Title (2020)/Title (2020)";
                    }
                    p.muted.small {
                        "A destination ending in " code { "/" } " keeps the file name. It overrides the format."
                    }
                }
                div.actions {
                    button type="submit" { "Preview" }
                    button.primary type="submit" formaction={ "/item/" (id) "/apply" } { "Apply" }
                    span.spacer {}
                    button.ghost type="submit" formaction={ "/item/" (id) "/retry" }
                        title="Run automatic identification again" { "Retry automatic" }
                    @if manual {
                        button.danger type="submit" formaction={ "/item/" (id) "/dismiss" }
                            title="Take it off this list" { "Cancel" }
                    } @else {
                        button.danger type="submit" formaction={ "/item/" (id) "/dismiss" }
                            title="Leave these files alone" { "Dismiss" }
                    }
                }
            }
        }
    };
    layout("Fix", Nav::Review, body)
}

/// The variables the default format of `kind` needs (shown as a hint).
fn needed_vars(kind: Kind) -> Markup {
    let (need, optional): (&[&str], &[&str]) = match kind {
        Kind::Tv => (&["show", "season", "episode"], &["year", "episode_title"]),
        Kind::Movie => (&["title"], &["year", "part"]),
        Kind::Ebook => (&["author", "title"], &["series"]),
        Kind::Audiobook => (&["author", "title"], &["series", "series_index"]),
        Kind::Auto | Kind::Generic => (&["original_name"], &[]),
    };
    let list = |names: &[&str]| {
        html! {
            @for (i, n) in names.iter().enumerate() {
                @if i > 0 { ", " }
                code { (n) }
            }
        }
    };
    html! {
        (list(need))
        @if !optional.is_empty() { " (optional " (list(optional)) ")" }
    }
}

/// `GET /add`: the watch folders, or one page of a folder inside a watch input.
pub fn add(
    watches: &[(PathBuf, PathBuf, Kind)],
    list: Option<&EntryList>,
    error: Option<&str>,
) -> Markup {
    let body = html! {
        div.page-head {
            h1 { "Add an item by hand" }
            p.muted {
                "Pick a file or folder from a watch folder, then fill in its details (title, author, series, ...) \
    yourself. It is placed like any other download, with its sidecars, journal entry and undo. \
    A folder moves as one unit. To add something new, put it in a watch folder first."
            }
        }
        (flash(error, "err"))
        @match list {
            None => div.watches {
                @for (input, output, kind) in watches {
                    a.card.watch href=(dir_href(input)) {
                        span.badge.kind { (kind) }
                        code.in { (input.display()) }
                        span.muted.small { "→ library " code { (output.display()) } }
                    }
                }
            },
            Some(l) => {
                div.crumbs {
                    a.btn.ghost href=(l.up) { "↑ Up" }
                    code { (l.dir) }
                }
                @let filtered = !l.q.is_empty() || l.unplaced;
                @if l.total == 0 && !filtered {
                    p.panel.muted { "This folder is empty." }
                } @else {
                    (search_bar("/add", &l.q, "Search this folder…", &[("dir", &l.dir)], Some(l.unplaced)))
                    div #list data-api="/api/entries" data-dir=(l.dir) data-q=(l.q)
                        data-unplaced=[l.unplaced.then_some("1")] {
                        @if l.total == 0 { (no_matches(&l.q)) }
                        ul.rows {
                            @for e in &l.entries {
                                li class={ "row " (if e.dir { "dir" } else { "file" }) } {
                                    span.name {
                                        @match &e.href {
                                            Some(h) => a href=(h) { (e.name) "/" },
                                            None => (e.name),
                                        }
                                    }
                                    @if !e.dir {
                                        @match &e.status {
                                            Some(s) => span.chip title=(s) { (s) },
                                            None => span.chip.new { "new" },
                                        }
                                    }
                                    (import_form(&e.path, e.dir, e.placed))
                                }
                            }
                        }
                        @let dir = url_encode(&l.dir);
                        @let extra = format!("{}{}", q_param(&l.q), if l.unplaced { "&unplaced=1" } else { "" });
                        (pager(l.page, l.pages, l.total, |n| format!("/add?dir={dir}&page={n}{extra}")))
                    }
                }
            },
        }
        form.panel method="post" action="/add" {
            h2 { "Or enter a path" }
            label.field {
                span { "File or folder inside a watch folder" }
                input name="path" placeholder="/data/downloads/books/My Book.epub";
            }
            div.actions { button.primary type="submit" { "Add" } }
        }
    };
    layout("Add item", Nav::Add, body)
}

fn import_form(path: &str, dir: bool, placed: bool) -> Markup {
    html! {
        form.inline method="post" action="/add" {
            input type="hidden" name="path" value=(path);
            @if placed {
                button.small type="submit" title="Import it again with new details; the earlier placement is undone when you apply" { "Re-import" }
            } @else {
                button.small type="submit" { @if dir { "Import folder" } @else { "Import" } }
            }
        }
    }
}

/// One undoable batch of the history (`app.js` builds the same markup).
fn history_card(b: &HistoryBatch, page: usize, q: &str) -> Markup {
    html! {
        article.card {
            div.card-head {
                span.card-title title=(b.title) { (b.title) }
                span.ago { (b.ago) }
            }
            div.badges { span.badge.kind { (b.action) } }
            ul.moves {
                @for (src, dst) in &b.moves {
                    li {
                        code.src title=(src) { (src) }
                        span.arrow { "↓" }
                        code.dst title=(dst) { (dst) }
                    }
                }
            }
            div.actions {
                form.inline method="post" action={ "/history/" (b.batch) "/undo" } {
                    input type="hidden" name="page" value=(page);
                    @if !q.is_empty() { input type="hidden" name="q" value=(q); }
                    button.danger type="submit" title="Revert this batch" { "Undo" }
                }
            }
        }
    }
}

/// `GET /history`: recent operations from the journal, grouped by batch, each undoable.
pub fn history(list: &HistoryList, msg: Option<&str>, error: Option<&str>) -> Markup {
    let body = html! {
        (flash(msg, "ok"))
        (flash(error, "err"))
        div.page-head {
            h1 { "History" }
            p.muted {
                "What afrs placed in your libraries, newest first. " b { "Undo" }
                " removes the library copy (or moves the file back), like " code { "afrs undo" } "."
            }
        }
        @if list.total == 0 && list.q.is_empty() {
            section.empty {
                h1 { "Nothing placed yet" }
                p.muted { "Operations show up here as soon as files are processed." }
            }
        } @else {
            (search_bar("/history", &list.q, "Search source or destination…", &[], None))
            div #list data-api="/api/history" data-q=(list.q) {
                @if list.total == 0 {
                    (no_matches(&list.q))
                } @else {
                    div.cards { @for b in &list.batches { (history_card(b, list.page, &list.q)) } }
                }
                @let q = q_param(&list.q);
                (pager(list.page, list.pages, list.total, |n| format!("/history?page={n}{q}")))
            }
        }
    };
    layout("History", Nav::History, body)
}

pub fn not_found() -> Markup {
    layout(
        "Not found",
        Nav::Review,
        html! {
            section.empty {
                h1 { "Not found" }
                p { "That item is gone (already fixed or dismissed)." }
                p { a.btn href="/" { "Back to the list" } }
            }
        },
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

    #[test]
    fn escapes_values() {
        let m = flash(Some("<b>\"x\""), "ok").into_string();
        assert_eq!(
            m,
            "<p class=\"flash ok\" role=\"status\">&lt;b&gt;&quot;x&quot;</p>"
        );
    }
}
