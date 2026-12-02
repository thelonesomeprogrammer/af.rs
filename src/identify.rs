//! Decide what a file is and collect its template variables.

use std::path::Path;

use regex::Regex;

use crate::classify::{FileClass, classify, ext_lower, is_sample};
use crate::config::Kind;
use crate::meta::embedded::{self, BookMeta};
use crate::parse::{book, common, movie, tv};
use crate::template::Vars;

pub const GENERIC_FORMAT: &str = "{original_name}";
pub const TV_FORMAT: &str = "{show}[ ({year})]/Season {season:02}/{show} - S{season:02}E{episode:02}[-E{episode_end:02}][ - {episode_title}]";
pub const TV_DATE_FORMAT: &str =
    "{show}[ ({year})]/Season {season}/{show} - {air_date}[ - {episode_title}]";
pub const TV_ABSOLUTE_FORMAT: &str = "{show}[ ({year})]/{show} - {absolute:02}[ - {episode_title}]";
pub const MOVIE_FORMAT: &str = "{title}[ ({year})]/{title}[ ({year})][ - pt{part}]";
pub const EBOOK_FORMAT: &str = "{author}/[{series}/]{title}[ - Part {part}]";
/// Ends with `/`: a folder; files keep their names inside it.
pub const AUDIOBOOK_FORMAT: &str = "{author}/[{series}/][{series_index} - ]{title}[/Part {part}]/";

/// Result of identifying one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ident {
    /// Rename the file using these variables and the watch's format, or `default_format`.
    Matched {
        kind: Kind,
        vars: Vars,
        default_format: &'static str,
    },
    /// Leave the file alone, for the given reason: it is not something this watch handles.
    Ignored(String),
    /// The file is something this watch handles, but its name could not be understood.
    Unidentified(String),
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
        (Kind::Ebook | Kind::Auto, FileClass::Ebook) => identify_book(Kind::Ebook, file, rel, vars),
        (Kind::Ebook, _) => Ident::Ignored("not an ebook".into()),
        (Kind::Audiobook, FileClass::Audio) => identify_book(Kind::Audiobook, file, rel, vars),
        (Kind::Auto, FileClass::Audio)
            if matches!(ext_lower(file).as_deref(), Some("m4b" | "aax" | "aaxc")) =>
        {
            identify_book(Kind::Audiobook, file, rel, vars)
        }
        (Kind::Auto, FileClass::Audio)
            if crate::audiobook::looks_like_audiobook(rel, std::slice::from_ref(&file.to_path_buf())) =>
        {
            identify_book(Kind::Audiobook, file, rel, vars)
        }
        (Kind::Auto, FileClass::Audio) => Ident::Ignored(
            "audio file that does not look like an audiobook (use kind = \"audiobook\" to treat all audio as books)".into(),
        ),
        (Kind::Audiobook, _) => Ident::Ignored("not an audio file".into()),
        (Kind::Auto, FileClass::Subtitle) => {
            Ident::Ignored("subtitles are handled with their video".into())
        }
        (Kind::Auto, FileClass::Other) => Ident::Ignored("unknown file type".into()),
        (Kind::Generic, _) => unreachable!("handled above"),
    }
}

fn embedded_meta(kind: Kind, file: &Path) -> BookMeta {
    let res = match (kind, ext_lower(file).as_deref()) {
        (Kind::Ebook, Some("epub")) => embedded::epub(file),
        (Kind::Audiobook, _) => embedded::audio(file),
        _ => return BookMeta::default(),
    };
    res.unwrap_or_else(|e| {
        tracing::debug!("no embedded metadata in {}: {e:#}", file.display());
        BookMeta::default()
    })
}

/// Variables from a book file's embedded metadata alone (EPUB package document or audio
/// tags), plus the base variables. `None` if the file carries no title, or for other kinds.
pub fn tag_vars(kind: Kind, file: &Path) -> Option<Vars> {
    if !matches!(kind, Kind::Ebook | Kind::Audiobook) {
        return None;
    }
    tags_into_vars(embedded_meta(kind, file), base_vars(file))
}

/// Like [`tag_vars`], for a multi-file audiobook folder: the tags of its first audio file.
pub fn dir_tag_vars(dir: &Path, first_audio: &Path) -> Option<Vars> {
    let meta = embedded::audio_info(first_audio).ok()?.meta;
    let mut vars = Vars::new();
    if let Some(n) = dir.file_name().and_then(|n| n.to_str()) {
        vars.insert("original_name".into(), n.into());
    }
    tags_into_vars(meta, vars)
}

fn tags_into_vars(mut meta: BookMeta, mut vars: Vars) -> Option<Vars> {
    book::take_part(&mut meta);
    meta.title.as_ref()?;
    meta.into_vars(&mut vars);
    Some(vars)
}

fn identify_book(kind: Kind, file: &Path, rel: &Path, mut vars: Vars) -> Ident {
    let mut meta = embedded_meta(kind, file);
    meta.fill_from(book::parse(rel, false));
    book::take_part(&mut meta);
    if meta.title.is_none() {
        return Ident::Unidentified("no book title found".into());
    }
    meta.into_vars(&mut vars);
    let default_format = if kind == Kind::Ebook {
        EBOOK_FORMAT
    } else {
        AUDIOBOOK_FORMAT
    };
    Ident::Matched {
        kind,
        vars,
        default_format,
    }
}

/// Identify a multi-file audiobook folder from the tags of its first audio file and the folder
/// names (`Author/Series/01 - Title`).
pub fn identify_audiobook_dir(dir: &Path, rel_dir: &Path, first_audio: &Path) -> Ident {
    let mut vars = Vars::new();
    if let Some(n) = dir.file_name().and_then(|n| n.to_str()) {
        vars.insert("original_name".into(), n.into());
    }
    // Only the album names the book: a chapter file's track title is the chapter's.
    let mut meta = embedded::audio_info(first_audio)
        .map(|i| i.meta)
        .unwrap_or_else(|e| {
            tracing::debug!("no embedded metadata in {}: {e:#}", first_audio.display());
            BookMeta::default()
        });
    // Chapter files often carry no album, or no artist: prefer the folder then.
    let from_dirs = book::parse(rel_dir, true);
    if meta.title.is_none() || meta.author.is_none() {
        let tags = std::mem::take(&mut meta);
        meta = from_dirs;
        meta.fill_from(tags);
    } else {
        meta.fill_from(from_dirs);
    }
    book::take_part(&mut meta);
    if meta.title.is_none() {
        return Ident::Unidentified("no book title found".into());
    }
    meta.into_vars(&mut vars);
    Ident::Matched {
        kind: Kind::Audiobook,
        vars,
        default_format: AUDIOBOOK_FORMAT,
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
        return Ident::Unidentified("no season/episode found in the name".into());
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
        None => Ident::Unidentified("no movie title found in the name".into()),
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
    Some(render_dest(t, vars, file))
}

/// Render `format` for `file` (relative to the library root). A folder format keeps the file
/// name; otherwise the file's extension is appended.
pub fn render_dest(
    format: &crate::template::Template,
    vars: &Vars,
    file: &Path,
) -> Result<std::path::PathBuf, crate::template::TemplateError> {
    if format.is_dir_format() {
        format
            .render_path(vars, None)
            .map(|p| p.join(file.file_name().unwrap_or_default()))
    } else {
        format.render_path(vars, vars.get("ext").map(String::as_str))
    }
}

/// The default naming format for `kind`, given the variables (TV picks the episode, date or
/// absolute numbering format).
pub fn default_format(kind: Kind, vars: &Vars) -> &'static str {
    match kind {
        Kind::Tv if vars.contains_key("air_date") => TV_DATE_FORMAT,
        Kind::Tv if !vars.contains_key("season") && vars.contains_key("absolute") => {
            TV_ABSOLUTE_FORMAT
        }
        Kind::Tv => TV_FORMAT,
        Kind::Movie => MOVIE_FORMAT,
        Kind::Ebook => EBOOK_FORMAT,
        Kind::Audiobook => AUDIOBOOK_FORMAT,
        Kind::Auto | Kind::Generic => GENERIC_FORMAT,
    }
}

/// A concrete kind for a file the watch could not identify: the watch's own kind, or for
/// `auto`, a guess from the file type.
pub fn fallback_kind(watch_kind: Kind, file: &Path) -> Kind {
    if watch_kind != Kind::Auto {
        return watch_kind;
    }
    match classify(file) {
        FileClass::Video => Kind::Movie,
        FileClass::Ebook => Kind::Ebook,
        FileClass::Audio => Kind::Audiobook,
        _ => Kind::Generic,
    }
}
