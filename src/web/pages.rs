//! HTML pages of the review UI: plain server-rendered forms, no JavaScript.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use super::util::esc;
use crate::config::Kind;
use crate::meta::Lookup;
use crate::pipeline::{Fix, Plan};
use crate::review::ReviewItem;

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
<body><header><a href=\"/\" class=\"brand\">afrs</a><span>review</span></header>\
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
<p>Every download was identified automatically.</p></section>",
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
<button type=\"submit\" class=\"danger\" formaction=\"/item/{id}/dismiss\" title=\"Leave these files alone\">Dismiss</button></div></form>"
    ));
    layout("Fix", &b)
}

pub fn not_found() -> String {
    layout(
        "Not found",
        "<h1>Not found</h1><p>That item is gone (already fixed or dismissed). <a href=\"/\">Back to the list</a>.</p>",
    )
}
