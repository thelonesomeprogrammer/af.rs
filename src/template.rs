//! Naming-format language.
//!
//! ```text
//! {show} ({year})/Season {season:02}/{show} - S{season:02}E{episode:02}[ - {episode_title}]
//! ```
//!
//! * `{name}` inserts a variable. Rendering fails if it is missing, unless it is inside `[...]`.
//! * `{name:spec[:spec...]}` applies formatting:
//!   * `02`, `3`, ...: zero-pad numbers to that width
//!   * `upper`, `lower`: change the case
//!   * `sort`: move a leading article to the end ("The Office" becomes "Office, The")
//!   * `initial`: the first letter (handy for `A-Z` buckets)
//! * `[ ... ]` is an optional group. It is dropped if any variable inside it is missing or empty.
//!   Groups nest.
//! * `\x` inserts `x` literally (`\[`, `\{`, `\\`).
//! * `/` separates directories. Slashes inside variable values never create directories.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

/// Variables available to a template.
pub type Vars = BTreeMap<String, String>;

/// Maximum length of one path component in bytes (ext4, xfs, btrfs, zfs).
pub const MAX_COMPONENT_BYTES: usize = 255;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Node {
    Lit(String),
    Var { name: String, specs: Vec<Spec> },
    Opt(Vec<Node>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Spec {
    Pad(usize),
    Upper,
    Lower,
    Sort,
    Initial,
}

/// A parsed naming format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    nodes: Vec<Node>,
    source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    #[error("unclosed `{{` starting at byte {0}")]
    UnclosedVar(usize),
    #[error("unclosed `[` starting at byte {0}")]
    UnclosedGroup(usize),
    #[error("unexpected `{0}` at byte {1} (escape it as `\\{0}`)")]
    Unexpected(char, usize),
    #[error("empty variable name at byte {0}")]
    EmptyVar(usize),
    #[error("unknown format spec `{1}` for variable `{0}`")]
    BadSpec(String, String),
    #[error("variable `{0}` is not available")]
    Missing(String),
    #[error("the format renders an empty path")]
    EmptyPath,
}

impl Template {
    pub fn parse(src: &str) -> Result<Self, TemplateError> {
        let chars: Vec<(usize, char)> = src.char_indices().collect();
        let mut pos = 0;
        let nodes = parse_seq(&chars, &mut pos, None)?;
        Ok(Self {
            nodes,
            source: src.to_string(),
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// True if the template references the variable `name` anywhere.
    pub fn uses(&self, name: &str) -> bool {
        fn walk(nodes: &[Node], name: &str) -> bool {
            nodes.iter().any(|n| match n {
                Node::Var { name: v, .. } => v == name,
                Node::Opt(inner) => walk(inner, name),
                Node::Lit(_) => false,
            })
        }
        walk(&self.nodes, name)
    }

    /// True if the template ends with `/`, meaning it names a directory. The file keeps its
    /// original name inside that directory.
    pub fn is_dir_format(&self) -> bool {
        self.source.trim_end().ends_with('/') && !self.source.trim_end().ends_with("\\/")
    }

    /// Render to a raw string. Slashes inside variable values are replaced so they cannot
    /// create directories. Components are not sanitized yet; see [`Template::render_path`].
    pub fn render(&self, vars: &Vars) -> Result<String, TemplateError> {
        let mut out = String::new();
        render_seq(&self.nodes, vars, &mut out)?;
        Ok(out)
    }

    /// Render to a relative path with every component sanitized and capped at 255 bytes.
    /// If `ext` is given and the template does not use `{ext}`, it is appended to the last
    /// component (and preserved when that component is truncated).
    pub fn render_path(&self, vars: &Vars, ext: Option<&str>) -> Result<PathBuf, TemplateError> {
        let raw = self.render(vars)?;
        let mut parts: Vec<String> = raw
            .split('/')
            .map(sanitize_component)
            .filter(|c| !c.is_empty())
            .collect();
        if parts.is_empty() {
            return Err(TemplateError::EmptyPath);
        }
        let append_ext = ext.filter(|e| !e.is_empty() && !self.uses("ext"));
        let last = parts.len() - 1;
        for (i, p) in parts.iter_mut().enumerate() {
            let e = if i == last { append_ext } else { None };
            *p = cap_component(p, e);
        }
        Ok(parts.iter().collect())
    }
}

impl fmt::Display for Template {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)
    }
}

fn parse_seq(
    chars: &[(usize, char)],
    pos: &mut usize,
    group_start: Option<usize>,
) -> Result<Vec<Node>, TemplateError> {
    let mut nodes = Vec::new();
    let mut lit = String::new();
    let flush = |lit: &mut String, nodes: &mut Vec<Node>| {
        if !lit.is_empty() {
            nodes.push(Node::Lit(std::mem::take(lit)));
        }
    };
    while *pos < chars.len() {
        let (at, c) = chars[*pos];
        match c {
            '\\' => {
                *pos += 1;
                match chars.get(*pos) {
                    Some(&(_, e)) => lit.push(e),
                    None => lit.push('\\'),
                }
                *pos += 1;
            }
            '{' => {
                flush(&mut lit, &mut nodes);
                *pos += 1;
                let mut body = String::new();
                loop {
                    match chars.get(*pos) {
                        None => return Err(TemplateError::UnclosedVar(at)),
                        Some(&(_, '}')) => {
                            *pos += 1;
                            break;
                        }
                        Some(&(_, ch)) => {
                            body.push(ch);
                            *pos += 1;
                        }
                    }
                }
                nodes.push(parse_var(&body, at)?);
            }
            '}' => return Err(TemplateError::Unexpected('}', at)),
            '[' => {
                flush(&mut lit, &mut nodes);
                *pos += 1;
                let inner = parse_seq(chars, pos, Some(at))?;
                nodes.push(Node::Opt(inner));
            }
            ']' => {
                if group_start.is_some() {
                    *pos += 1;
                    flush(&mut lit, &mut nodes);
                    return Ok(nodes);
                }
                return Err(TemplateError::Unexpected(']', at));
            }
            _ => {
                lit.push(c);
                *pos += 1;
            }
        }
    }
    if let Some(start) = group_start {
        return Err(TemplateError::UnclosedGroup(start));
    }
    flush(&mut lit, &mut nodes);
    Ok(nodes)
}

fn parse_var(body: &str, at: usize) -> Result<Node, TemplateError> {
    let mut it = body.split(':');
    let name = it.next().unwrap_or_default().trim().to_string();
    if name.is_empty() {
        return Err(TemplateError::EmptyVar(at));
    }
    let specs = it
        .map(|s| {
            let s = s.trim();
            match s {
                "upper" => Ok(Spec::Upper),
                "lower" => Ok(Spec::Lower),
                "sort" => Ok(Spec::Sort),
                "initial" => Ok(Spec::Initial),
                _ => s
                    .parse::<usize>()
                    .ok()
                    .filter(|w| (1..=10).contains(w))
                    .map(Spec::Pad)
                    .ok_or_else(|| TemplateError::BadSpec(name.clone(), s.to_string())),
            }
        })
        .collect::<Result<_, _>>()?;
    Ok(Node::Var { name, specs })
}

fn render_seq(nodes: &[Node], vars: &Vars, out: &mut String) -> Result<(), TemplateError> {
    for n in nodes {
        match n {
            Node::Lit(s) => out.push_str(s),
            Node::Var { name, specs } => {
                let v = vars
                    .get(name)
                    .filter(|v| !v.trim().is_empty())
                    .ok_or_else(|| TemplateError::Missing(name.clone()))?;
                out.push_str(&apply_specs(v, specs).replace(['/', '\\'], "-"));
            }
            Node::Opt(inner) => {
                let mut tmp = String::new();
                match render_seq(inner, vars, &mut tmp) {
                    Ok(()) => out.push_str(&tmp),
                    Err(TemplateError::Missing(_)) => {}
                    Err(e) => return Err(e),
                }
            }
        }
    }
    Ok(())
}

fn apply_specs(v: &str, specs: &[Spec]) -> String {
    let mut s = v.trim().to_string();
    for spec in specs {
        s = match spec {
            Spec::Upper => s.to_uppercase(),
            Spec::Lower => s.to_lowercase(),
            Spec::Sort => sort_name(&s),
            Spec::Initial => initial(&s),
            Spec::Pad(w) => pad_number(&s, *w),
        };
    }
    s
}

/// Zero-pads the integer part of a number: `1` becomes `01`, `1.5` becomes `01.5`, `12-13`
/// becomes `12-13`. Non-numbers are returned unchanged.
fn pad_number(s: &str, width: usize) -> String {
    let digits = s.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return s.to_string();
    }
    let (num, rest) = s.split_at(digits);
    format!("{num:0>width$}{rest}")
}

/// "The Office" becomes "Office, The".
pub fn sort_name(s: &str) -> String {
    for article in ["The ", "A ", "An "] {
        if let Some(rest) = s.strip_prefix(article)
            && !rest.is_empty()
        {
            return format!("{rest}, {}", article.trim_end());
        }
    }
    s.to_string()
}

fn initial(s: &str) -> String {
    let sorted = sort_name(s);
    match sorted.chars().find(|c| c.is_alphanumeric()) {
        Some(c) if c.is_ascii_digit() => "#".into(),
        Some(c) => c.to_uppercase().collect(),
        None => "#".into(),
    }
}

/// Make one path component safe on Linux, Windows/SMB shares and macOS:
/// `: ` becomes ` - `, other `:` become `-`, `<>"|?*` and control characters are removed,
/// whitespace runs collapse, and leading or trailing dots and spaces are trimmed.
pub fn sanitize_component(s: &str) -> String {
    let s = s.replace(": ", " - ").replace(':', "-");
    let mut out = String::with_capacity(s.len());
    let mut last_space = false;
    for c in s.chars() {
        if matches!(c, '<' | '>' | '"' | '|' | '?' | '*' | '/' | '\\') || c.is_control() {
            continue;
        }
        if c.is_whitespace() {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
    }
    out.trim_matches(|c: char| c == ' ' || c == '.').to_string()
}

/// Truncate `name` (plus `.ext`) to [`MAX_COMPONENT_BYTES`] on a char boundary, keeping the
/// extension intact.
pub fn cap_component(name: &str, ext: Option<&str>) -> String {
    let suffix = ext
        .map(|e| format!(".{}", e.trim_start_matches('.')))
        .unwrap_or_default();
    let budget = MAX_COMPONENT_BYTES.saturating_sub(suffix.len());
    let mut stem = name;
    if stem.len() > budget {
        let mut cut = budget;
        while !stem.is_char_boundary(cut) {
            cut -= 1;
        }
        stem = stem[..cut].trim_end_matches([' ', '.']);
    }
    format!("{stem}{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> Vars {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn render(t: &str, v: &[(&str, &str)]) -> Result<String, TemplateError> {
        Template::parse(t)?.render(&vars(v))
    }

    #[test]
    fn variables_and_literals() {
        assert_eq!(
            render("{a} and {b}", &[("a", "x"), ("b", "y")]).unwrap(),
            "x and y"
        );
        assert_eq!(render("plain", &[]).unwrap(), "plain");
    }

    #[test]
    fn missing_variable_is_an_error() {
        assert_eq!(render("{a}", &[]), Err(TemplateError::Missing("a".into())));
        assert_eq!(
            render("{a}", &[("a", "  ")]),
            Err(TemplateError::Missing("a".into()))
        );
    }

    #[test]
    fn padding() {
        let v = [("s", "1"), ("e", "12"), ("x", "1.5"), ("n", "pilot")];
        assert_eq!(render("S{s:02}E{e:02}", &v).unwrap(), "S01E12");
        assert_eq!(render("{e:3}", &v).unwrap(), "012");
        assert_eq!(render("{x:02}", &v).unwrap(), "01.5");
        assert_eq!(render("{n:02}", &v).unwrap(), "pilot");
    }

    #[test]
    fn case_sort_initial_and_chaining() {
        let v = [("t", "The Office")];
        assert_eq!(render("{t:upper}", &v).unwrap(), "THE OFFICE");
        assert_eq!(render("{t:lower}", &v).unwrap(), "the office");
        assert_eq!(render("{t:sort}", &v).unwrap(), "Office, The");
        assert_eq!(render("{t:sort:upper}", &v).unwrap(), "OFFICE, THE");
        assert_eq!(render("{t:initial}", &v).unwrap(), "O");
        assert_eq!(render("{t:initial}", &[("t", "24")]).unwrap(), "#");
        assert_eq!(sort_name("A"), "A");
    }

    #[test]
    fn bad_specs_and_syntax() {
        assert!(matches!(
            Template::parse("{a:bogus}"),
            Err(TemplateError::BadSpec(..))
        ));
        assert!(matches!(
            Template::parse("{a:0}"),
            Err(TemplateError::BadSpec(..))
        ));
        assert_eq!(Template::parse("x {a"), Err(TemplateError::UnclosedVar(2)));
        assert_eq!(Template::parse("[x"), Err(TemplateError::UnclosedGroup(0)));
        assert_eq!(
            Template::parse("x]"),
            Err(TemplateError::Unexpected(']', 1))
        );
        assert_eq!(
            Template::parse("x}"),
            Err(TemplateError::Unexpected('}', 1))
        );
        assert_eq!(Template::parse("{}"), Err(TemplateError::EmptyVar(0)));
    }

    #[test]
    fn optional_groups() {
        let t = "{show}[ - {title}]";
        assert_eq!(render(t, &[("show", "S")]).unwrap(), "S");
        assert_eq!(
            render(t, &[("show", "S"), ("title", "T")]).unwrap(),
            "S - T"
        );
        // Nested: the outer group survives when only the inner one is missing.
        let t = "x[ ({a}[ #{b}])]";
        assert_eq!(render(t, &[("a", "A")]).unwrap(), "x (A)");
        assert_eq!(render(t, &[("a", "A"), ("b", "2")]).unwrap(), "x (A #2)");
        assert_eq!(render(t, &[("b", "2")]).unwrap(), "x");
        // Format errors inside groups still surface at parse time.
        assert!(Template::parse("[{a:nope}]").is_err());
    }

    #[test]
    fn escapes() {
        assert_eq!(render(r"\[{a}\] \{x\}", &[("a", "1")]).unwrap(), "[1] {x}");
        assert_eq!(render(r"a\\b", &[]).unwrap(), r"a\b");
    }

    #[test]
    fn slashes_in_values_do_not_create_dirs() {
        let t = Template::parse("{a}/{b}").unwrap();
        let p = t
            .render_path(&vars(&[("a", "AC/DC"), ("b", "x")]), None)
            .unwrap();
        assert_eq!(p, PathBuf::from("AC-DC/x"));
    }

    #[test]
    fn render_path_appends_ext_unless_used() {
        let v = vars(&[("t", "Movie"), ("ext", "mkv")]);
        let t = Template::parse("{t}/{t}").unwrap();
        assert_eq!(
            t.render_path(&v, Some("mkv")).unwrap(),
            PathBuf::from("Movie/Movie.mkv")
        );
        let t = Template::parse("{t}.{ext}").unwrap();
        assert_eq!(
            t.render_path(&v, Some("mkv")).unwrap(),
            PathBuf::from("Movie.mkv")
        );
        // An optional directory that disappears does not leave an empty component.
        let t = Template::parse("a/[{zz}/]{t}").unwrap();
        assert_eq!(t.render_path(&v, None).unwrap(), PathBuf::from("a/Movie"));
        assert_eq!(
            Template::parse("[{zz}]").unwrap().render_path(&v, None),
            Err(TemplateError::EmptyPath)
        );
    }

    #[test]
    fn dir_format_detection() {
        assert!(Template::parse("{a}/{b}/").unwrap().is_dir_format());
        assert!(!Template::parse("{a}/{b}").unwrap().is_dir_format());
    }

    #[test]
    fn sanitizing() {
        assert_eq!(
            sanitize_component("Star Wars: A New Hope"),
            "Star Wars - A New Hope"
        );
        assert_eq!(sanitize_component("10:30"), "10-30");
        assert_eq!(
            sanitize_component(r#"What? <Why> "Now" | * \ "#),
            "What Why Now"
        );
        assert_eq!(sanitize_component("  a\t\n b  "), "a b");
        assert_eq!(sanitize_component("Mr. ..."), "Mr");
        assert_eq!(sanitize_component(".."), "");
        assert_eq!(sanitize_component(".hidden"), "hidden");
        assert_eq!(sanitize_component("Amélie"), "Amélie");
    }

    #[test]
    fn components_are_capped_at_255_bytes() {
        let long = "é".repeat(200); // 400 bytes
        let t = Template::parse("{a}/{a}").unwrap();
        let p = t.render_path(&vars(&[("a", &long)]), Some("mkv")).unwrap();
        let comps: Vec<_> = p.iter().map(|c| c.to_str().unwrap().to_string()).collect();
        assert_eq!(comps.len(), 2);
        assert!(comps[0].len() <= MAX_COMPONENT_BYTES);
        assert!(comps[1].len() <= MAX_COMPONENT_BYTES, "{}", comps[1].len());
        assert!(comps[1].ends_with(".mkv"));
        assert_eq!(cap_component("short", Some("srt")), "short.srt");
        assert_eq!(cap_component(&"a".repeat(300), None).len(), 255);
    }
}
