//! Decide what a file is and collect its template variables.

use std::path::Path;

use regex::Regex;

use crate::classify::{FileClass, classify, is_sample};
use crate::config::Kind;
use crate::parse::{common, movie, tv};
use crate::template::Vars;

pub const GENERIC_FORMAT: &str = "{original_name}";
pub const TV_FORMAT: &str = "{show}[ ({year})]/Season {season:02}/{show} - S{season:02}E{episode:02}[-E{episode_end:02}][ - {episode_title}]";
pub const TV_DATE_FORMAT: &str =
    "{show}[ ({year})]/Season {season}/{show} - {air_date}[ - {episode_title}]";
pub const TV_ABSOLUTE_FORMAT: &str = "{show}[ ({year})]/{show} - {absolute:02}[ - {episode_title}]";
pub const MOVIE_FORMAT: &str = "{title}[ ({year})]/{title}[ ({year})][ - pt{part}]";

/// Result of identifying one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ident {
    /// Rename the file using these variables and the watch's format, or `default_format`.
    Matched {
        kind: Kind,
        vars: Vars,
        default_format: &'static str,
    },
    /// Leave the file alone, for the given reason.
    Ignored(String),
}

/// Base variables every kind gets: `original_name` (file stem), `ext` and `parent`.
pub fn base_vars(file: &Path) -> Vars {
    let mut v = Vars::new();
    if let Some(s) = file.file_stem().and_then(|s| s.to_str()) {
        v.insert("original_name".into(), s.into());
    }
    if let Some(e) = file.extension().and_then(|s| s.to_str()) {
        v.insert("ext".into(), e.into());
    }
    if let Some(p) = file
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
    {
        v.insert("parent".into(), p.into());
    }
    v
}

/// Identify `file`. `rel` is its path relative to the watch input; folder names inside the
/// input are used as context, folders above it are not.
pub fn identify(kind: Kind, file: &Path, rel: &Path, pattern: Option<&Regex>) -> Ident {
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let mut vars = base_vars(file);
    if let Some(re) = pattern {
        let Some(caps) = re.captures(name) else {
            return Ident::Ignored("does not match the watch's `match` pattern".into());
        };
        for (i, c) in caps.iter().enumerate().skip(1) {
            if let Some(c) = c {
                vars.insert(i.to_string(), c.as_str().to_string());
            }
        }
        for n in re.capture_names().flatten() {
            if let Some(c) = caps.name(n) {
                vars.insert(n.to_string(), c.as_str().to_string());
            }
        }
    }
    if kind == Kind::Generic {
        return Ident::Matched {
            kind,
            vars,
            default_format: GENERIC_FORMAT,
        };
    }

    let class = classify(file);
    match (kind, class) {
        (Kind::Tv | Kind::Movie | Kind::Auto, FileClass::Video) => {
            if is_sample(rel) {
                return Ident::Ignored("sample clip".into());
            }
            identify_video(kind, rel, vars)
        }
        (Kind::Tv | Kind::Movie, _) => Ident::Ignored("not a video file".into()),
        (Kind::Auto, FileClass::Subtitle) => {
            Ident::Ignored("subtitles are handled with their video".into())
        }
        (Kind::Auto, FileClass::Other) => Ident::Ignored("unknown file type".into()),
        (k, _) => Ident::Ignored(format!("{k} support is not implemented yet")),
    }
}

fn identify_video(kind: Kind, rel: &Path, mut vars: Vars) -> Ident {
    let stem = rel.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    common::tags(stem).into_vars(&mut vars);

    if kind != Kind::Movie
        && let Some(info) = tv::parse(rel)
    {
        let default_format = if info.air_date.is_some() {
            TV_DATE_FORMAT
        } else if info.season.is_none() {
            TV_ABSOLUTE_FORMAT
        } else {
            TV_FORMAT
        };
        info.into_vars(&mut vars);
        return Ident::Matched {
            kind: Kind::Tv,
            vars,
            default_format,
        };
    }
    if kind == Kind::Tv {
        return Ident::Ignored("no season/episode found in the name".into());
    }
    match movie::parse(rel) {
        Some(info) => {
            info.into_vars(&mut vars);
            Ident::Matched {
                kind: Kind::Movie,
                vars,
                default_format: MOVIE_FORMAT,
            }
        }
        None => Ident::Ignored("no movie title found in the name".into()),
    }
}

/// Render the destination of `file` (relative to the library root) using `format` or the
/// identified default. Returns `None` if the file is ignored.
pub fn destination(
    ident: &Ident,
    format: Option<&crate::template::Template>,
    file: &Path,
) -> Option<Result<std::path::PathBuf, crate::template::TemplateError>> {
    let Ident::Matched {
        vars,
        default_format,
        ..
    } = ident
    else {
        return None;
    };
    let parsed;
    let t = match format {
        Some(t) => t,
        None => match crate::template::Template::parse(default_format) {
            Ok(t) => {
                parsed = t;
                &parsed
            }
            Err(e) => return Some(Err(e)),
        },
    };
    Some(if t.is_dir_format() {
        t.render_path(vars, None)
            .map(|p| p.join(file.file_name().unwrap_or_default()))
    } else {
        t.render_path(vars, vars.get("ext").map(String::as_str))
    })
}
