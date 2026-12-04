//! Configuration: TOML file (`/config/af.toml` by default) with `AF_*` environment overrides.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// Default location of the config file inside the container.
pub const DEFAULT_CONFIG_PATH: &str = "/config/af.toml";

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub general: General,
    #[serde(default)]
    pub metadata: Metadata,
    #[serde(default)]
    pub web: Web,
    #[serde(default)]
    pub watch: Vec<Watch>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct General {
    /// A file must be unchanged (size + mtime) for this many seconds before it is processed.
    pub settle_secs: u64,
    /// Periodic rescan of all inputs (fallback for NFS/SMB where inotify does not fire). 0 = off.
    pub scan_interval_secs: u64,
    /// Use inotify to notice new files immediately. Turn off for network shares where it
    /// does not work, and rely on `scan_interval_secs`.
    pub inotify: bool,
    /// Default action for every watch.
    pub action: Action,
    /// Default conflict policy for every watch.
    pub conflict: Conflict,
    /// When a hardlink fails because source and destination are on different filesystems, copy instead.
    pub fallback_copy: bool,
    /// SQLite database file holding the journal, the review queue and
    /// the metadata and scan caches. Default: `afrs.db` next to `journal`
    /// (`/config/afrs.db`).
    pub database: Option<PathBuf>,
    /// Legacy append-only journal file. Imported into the database once, then renamed to
    /// `*.imported`. Its folder is also the default location of the database.
    pub journal: PathBuf,
    /// Legacy metadata cache folder, imported into the database once.
    pub cache_dir: PathBuf,
    /// What to do with a file that cannot be identified with confidence: `hold` it for review
    /// in the web UI, or `place` it under the name parsed from the file. Defaults to `hold`
    /// when the web UI is enabled and `place` otherwise.
    pub uncertain: Option<Uncertain>,
    /// Legacy review queue file, imported into the database once.
    pub review_file: PathBuf,
}

impl General {
    /// Where the database lives: `database`, or `afrs.db` next to the journal.
    pub fn database_path(&self) -> PathBuf {
        self.database.clone().unwrap_or_else(|| {
            self.journal
                .parent()
                .unwrap_or(std::path::Path::new(""))
                .join("afrs.db")
        })
    }
}

impl Default for General {
    fn default() -> Self {
        Self {
            settle_secs: 30,
            scan_interval_secs: 300,
            inotify: true,
            action: Action::Hardlink,
            conflict: Conflict::Skip,
            fallback_copy: true,
            database: None,
            journal: PathBuf::from("/config/journal.jsonl"),
            cache_dir: PathBuf::from("/config/cache"),
            uncertain: None,
            review_file: PathBuf::from("/config/review.json"),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Metadata {
    /// TMDB v3 API key or v4 read access token. Empty/absent disables TMDB lookups.
    pub tmdb_api_key: Option<String>,
    pub tmdb_url: String,
    pub language: String,
    /// Base URL of a rreading-glasses instance used for book metadata. Empty disables lookups.
    pub books_url: String,
    /// Audible marketplace used for audiobook metadata: us, uk, de, fr, ca, au, it, es, in,
    /// jp. Empty disables Audible lookups.
    pub audible_region: String,
    /// HTTP timeout for metadata lookups.
    pub timeout_secs: u64,
    /// How long cached metadata responses stay valid.
    pub cache_ttl_hours: u64,
}

impl Default for Metadata {
    fn default() -> Self {
        Self {
            tmdb_api_key: None,
            tmdb_url: "https://api.themoviedb.org/3".into(),
            language: "en-US".into(),
            books_url: "https://api.bookinfo.pro".into(),
            audible_region: "us".into(),
            timeout_secs: 15,
            cache_ttl_hours: 168,
        }
    }
}

/// The optional review web UI.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields, default)]
pub struct Web {
    /// Address to listen on, e.g. `0.0.0.0:8080`. Unset = no web UI.
    pub listen: Option<String>,
    /// Password for HTTP basic auth (any user name). Unset = no authentication.
    pub password: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Watch {
    pub input: PathBuf,
    pub output: PathBuf,
    #[serde(default)]
    pub kind: Kind,
    /// Regex matched against the file name (generic kind: captures become `{1}`, `{2}`, ...;
    /// other kinds: files that do not match are ignored).
    #[serde(default, rename = "match")]
    pub pattern: Option<String>,
    /// Naming format; defaults depend on `kind`.
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub action: Option<Action>,
    #[serde(default)]
    pub conflict: Option<Conflict>,
}

macro_rules! str_enum {
    ($(#[$m:meta])* $name:ident { $($var:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name { $($var),+ }

        impl $name {
            pub const ALL: &'static [&'static str] = &[$($s),+];
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$var => $s),+ }
            }
        }

        impl FromStr for $name {
            type Err = anyhow::Error;
            fn from_str(s: &str) -> Result<Self> {
                match s.trim().to_ascii_lowercase().as_str() {
                    $($s => Ok(Self::$var),)+
                    other => bail!(
                        "unknown {} `{}` (expected one of: {})",
                        stringify!($name).to_ascii_lowercase(),
                        other,
                        Self::ALL.join(", ")
                    ),
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

str_enum!(
    /// What to do with a matched file.
    Action {
        Hardlink => "hardlink",
        Move => "move",
        Copy => "copy",
        Symlink => "symlink",
        Test => "test",
    }
);

str_enum!(
    /// What to do when the destination already exists.
    Conflict {
        Skip => "skip",
        Overwrite => "overwrite",
        RenameSuffix => "rename_suffix",
        ReplaceIfLarger => "replace_if_larger",
    }
);

str_enum!(
    /// What kind of files a watch handles.
    Kind {
        Auto => "auto",
        Tv => "tv",
        Movie => "movie",
        Ebook => "ebook",
        Audiobook => "audiobook",
        Generic => "generic",
    }
);

str_enum!(
    /// What to do with a file that could not be identified with confidence.
    Uncertain {
        Hold => "hold",
        Place => "place",
    }
);

#[allow(clippy::derivable_impls)] // the enum is generated by `str_enum!`
impl Default for Kind {
    fn default() -> Self {
        Kind::Auto
    }
}

impl Watch {
    pub fn action(&self, general: &General) -> Action {
        self.action.unwrap_or(general.action)
    }
    pub fn conflict(&self, general: &General) -> Conflict {
        self.conflict.unwrap_or(general.conflict)
    }
}

impl General {
    /// The effective `uncertain` policy (see [`General::uncertain`]).
    pub fn uncertain(&self, web: &Web) -> Uncertain {
        self.uncertain.unwrap_or(if web.listen.is_some() {
            Uncertain::Hold
        } else {
            Uncertain::Place
        })
    }
}

impl Config {
    /// Parse a TOML document.
    pub fn from_toml(s: &str) -> Result<Self> {
        Ok(toml::from_str(s)?)
    }

    /// Load the config the way the binary does:
    /// explicit path > `AF_CONFIG` > `/config/af.toml` if it exists > built-in defaults,
    /// then apply `AF_*` environment overrides.
    pub fn load(path: Option<&Path>, env: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let explicit = path.map(Path::to_path_buf).or_else(|| {
            env("AF_CONFIG")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        });
        let mut cfg = match explicit {
            Some(p) => Self::read(&p)?,
            None => {
                let p = Path::new(DEFAULT_CONFIG_PATH);
                if p.exists() {
                    Self::read(p)?
                } else {
                    Self::default()
                }
            }
        };
        cfg.apply_env(env)?;
        Ok(cfg)
    }

    fn read(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read config file {}", path.display()))?;
        Self::from_toml(&text).with_context(|| format!("invalid config file {}", path.display()))
    }

    /// Apply `AF_*` overrides. `AF_INPUT` + `AF_OUTPUT` define an extra watch, which makes a
    /// config file optional for simple single-folder setups.
    pub fn apply_env(&mut self, env: impl Fn(&str) -> Option<String>) -> Result<()> {
        let get = |k: &str| env(k).filter(|v| !v.trim().is_empty());
        fn num(k: &str, v: String) -> Result<u64> {
            v.trim()
                .parse()
                .with_context(|| format!("{k} must be a non-negative integer, got `{v}`"))
        }
        fn boolean(k: &str, v: String) -> Result<bool> {
            match v.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => Ok(true),
                "0" | "false" | "no" | "off" => Ok(false),
                _ => bail!("{k} must be true or false, got `{v}`"),
            }
        }

        if let Some(v) = get("AF_SETTLE_SECS") {
            self.general.settle_secs = num("AF_SETTLE_SECS", v)?;
        }
        if let Some(v) = get("AF_SCAN_INTERVAL_SECS") {
            self.general.scan_interval_secs = num("AF_SCAN_INTERVAL_SECS", v)?;
        }
        if let Some(v) = get("AF_INOTIFY") {
            self.general.inotify = boolean("AF_INOTIFY", v)?;
        }
        if let Some(v) = get("AF_ACTION") {
            self.general.action = v.parse().context("AF_ACTION")?;
        }
        if let Some(v) = get("AF_CONFLICT") {
            self.general.conflict = v.parse().context("AF_CONFLICT")?;
        }
        if let Some(v) = get("AF_FALLBACK_COPY") {
            self.general.fallback_copy = boolean("AF_FALLBACK_COPY", v)?;
        }
        if let Some(v) = get("AF_DATABASE") {
            self.general.database = Some(v.into());
        }
        if let Some(v) = get("AF_JOURNAL") {
            self.general.journal = v.into();
        }
        if let Some(v) = get("AF_CACHE_DIR") {
            self.general.cache_dir = v.into();
        }
        if let Some(v) = get("AF_UNCERTAIN") {
            self.general.uncertain = Some(v.parse().context("AF_UNCERTAIN")?);
        }
        if let Some(v) = get("AF_REVIEW_FILE") {
            self.general.review_file = v.into();
        }
        if let Some(v) = get("AF_WEB_LISTEN") {
            self.web.listen = Some(v.trim().to_string());
        }
        if let Some(v) = get("AF_WEB_PASSWORD") {
            self.web.password = Some(v);
        }
        if let Some(v) = get("AF_TMDB_API_KEY") {
            self.metadata.tmdb_api_key = Some(v);
        }
        if let Some(v) = get("AF_TMDB_URL") {
            self.metadata.tmdb_url = v;
        }
        if let Some(v) = get("AF_CACHE_TTL_HOURS") {
            self.metadata.cache_ttl_hours = num("AF_CACHE_TTL_HOURS", v)?;
        }
        if let Some(v) = get("AF_LANGUAGE") {
            self.metadata.language = v;
        }
        if let Some(v) = env("AF_BOOKS_URL") {
            // An explicitly empty value disables book lookups.
            self.metadata.books_url = v.trim().to_string();
        }
        if let Some(v) = env("AF_AUDIBLE_REGION") {
            // An explicitly empty value disables Audible lookups.
            self.metadata.audible_region = v.trim().to_ascii_lowercase();
        }

        match (get("AF_INPUT"), get("AF_OUTPUT")) {
            (Some(input), Some(output)) => {
                let kind = match get("AF_KIND") {
                    Some(k) => k.parse().context("AF_KIND")?,
                    None => Kind::Auto,
                };
                self.watch.push(Watch {
                    input: input.into(),
                    output: output.into(),
                    kind,
                    pattern: get("AF_MATCH"),
                    format: get("AF_FORMAT"),
                    action: None,
                    conflict: None,
                });
            }
            (Some(_), None) => bail!("AF_INPUT is set but AF_OUTPUT is missing"),
            (None, Some(_)) => bail!("AF_OUTPUT is set but AF_INPUT is missing"),
            (None, None) => {}
        }

        if self
            .web
            .listen
            .as_deref()
            .is_some_and(|l| l.trim().is_empty())
        {
            self.web.listen = None;
        }
        if self.web.password.as_deref().is_some_and(str::is_empty) {
            self.web.password = None;
        }
        // Empty API key in the file means "disabled".
        if self
            .metadata
            .tmdb_api_key
            .as_deref()
            .is_some_and(|k| k.trim().is_empty())
        {
            self.metadata.tmdb_api_key = None;
        }
        Ok(())
    }

    /// Check everything that can be checked before running. Returns every problem found.
    pub fn validate(&self) -> std::result::Result<(), ValidationErrors> {
        let mut errs = Vec::new();
        if self.watch.is_empty() {
            errs.push(
                "no watch folders configured (add a [[watch]] section or set AF_INPUT and AF_OUTPUT)"
                    .to_string(),
            );
        }
        for (i, w) in self.watch.iter().enumerate() {
            let at = format!("watch #{} ({})", i + 1, w.input.display());
            if w.input.as_os_str().is_empty() {
                errs.push(format!("{at}: `input` is empty"));
            } else if !w.input.is_dir() {
                errs.push(format!("{at}: input directory does not exist"));
            }
            if w.output.as_os_str().is_empty() {
                errs.push(format!("{at}: `output` is empty"));
            } else if w.output.starts_with(&w.input) && w.output != w.input {
                errs.push(format!(
                    "{at}: output {} is inside the input directory; that would make af reprocess its own output",
                    w.output.display()
                ));
            }
            if let Some(p) = &w.pattern
                && let Err(e) = regex::Regex::new(p)
            {
                errs.push(format!("{at}: invalid `match` regex: {e}"));
            }
            if let Some(f) = &w.format
                && let Err(e) = crate::template::Template::parse(f)
            {
                errs.push(format!("{at}: invalid `format`: {e}"));
            }
        }
        if let Some(l) = &self.web.listen
            && l.parse::<std::net::SocketAddr>().is_err()
        {
            errs.push(format!(
                "web.listen `{l}` is not a socket address (expected e.g. 0.0.0.0:8080)"
            ));
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(ValidationErrors(errs))
        }
    }
}

/// All problems found by [`Config::validate`].
#[derive(Debug, thiserror::Error)]
pub struct ValidationErrors(pub Vec<String>);

impl fmt::Display for ValidationErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{} configuration problem(s):", self.0.len())?;
        for e in &self.0 {
            writeln!(f, "  - {e}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn defaults_parse_from_empty_file() {
        let cfg = Config::from_toml("").unwrap();
        assert_eq!(cfg, Config::default());
        assert_eq!(cfg.general.action, Action::Hardlink);
    }

    #[test]
    fn full_file_parses() {
        let cfg = Config::from_toml(
            r#"
            [general]
            settle_secs = 5
            action = "move"
            conflict = "rename_suffix"
            [metadata]
            tmdb_api_key = "abc"
            [[watch]]
            input = "/in"
            output = "/out"
            kind = "tv"
            [[watch]]
            input = "/in2"
            output = "/out2"
            kind = "generic"
            match = '^x(\d+)'
            format = "{1}/{original_name}"
            action = "copy"
            "#,
        )
        .unwrap();
        assert_eq!(cfg.general.settle_secs, 5);
        assert_eq!(cfg.general.action, Action::Move);
        assert_eq!(cfg.general.conflict, Conflict::RenameSuffix);
        assert_eq!(cfg.watch.len(), 2);
        assert_eq!(cfg.watch[0].kind, Kind::Tv);
        assert_eq!(cfg.watch[0].action(&cfg.general), Action::Move);
        assert_eq!(cfg.watch[1].action(&cfg.general), Action::Copy);
        assert_eq!(cfg.watch[1].pattern.as_deref(), Some(r"^x(\d+)"));
    }

    #[test]
    fn unknown_action_is_rejected() {
        let err = Config::from_toml("[general]\naction = \"teleport\"").unwrap_err();
        assert!(format!("{err:#}").contains("teleport"), "{err:#}");
    }

    #[test]
    fn unknown_field_is_rejected() {
        assert!(Config::from_toml("[general]\nsettle = 5").is_err());
    }

    #[test]
    fn env_overrides_file_values() {
        let mut cfg = Config::from_toml(
            "[general]\nsettle_secs = 5\naction = \"move\"\n[metadata]\ntmdb_api_key = \"file\"",
        )
        .unwrap();
        cfg.apply_env(env_of(&[
            ("AF_SETTLE_SECS", "60"),
            ("AF_ACTION", "Copy"),
            ("AF_TMDB_API_KEY", "env"),
            ("AF_FALLBACK_COPY", "false"),
        ]))
        .unwrap();
        assert_eq!(cfg.general.settle_secs, 60);
        assert_eq!(cfg.general.action, Action::Copy);
        assert_eq!(cfg.metadata.tmdb_api_key.as_deref(), Some("env"));
        assert!(!cfg.general.fallback_copy);
    }

    #[test]
    fn env_only_config() {
        let mut cfg = Config::default();
        cfg.apply_env(env_of(&[
            ("AF_INPUT", "/data/in"),
            ("AF_OUTPUT", "/data/out"),
            ("AF_KIND", "movie"),
            ("AF_ACTION", "symlink"),
        ]))
        .unwrap();
        assert_eq!(cfg.watch.len(), 1);
        assert_eq!(cfg.watch[0].input, PathBuf::from("/data/in"));
        assert_eq!(cfg.watch[0].kind, Kind::Movie);
        assert_eq!(cfg.general.action, Action::Symlink);
    }

    #[test]
    fn env_errors_are_readable() {
        let mut cfg = Config::default();
        let e = cfg.apply_env(env_of(&[("AF_ACTION", "zap")])).unwrap_err();
        assert!(format!("{e:#}").contains("AF_ACTION"));
        let e = cfg.apply_env(env_of(&[("AF_INPUT", "/x")])).unwrap_err();
        assert!(e.to_string().contains("AF_OUTPUT"));
        let e = cfg
            .apply_env(env_of(&[("AF_SETTLE_SECS", "soon")]))
            .unwrap_err();
        assert!(e.to_string().contains("AF_SETTLE_SECS"));
    }

    #[test]
    fn empty_key_disables_tmdb() {
        let mut cfg = Config::from_toml("[metadata]\ntmdb_api_key = \"\"").unwrap();
        cfg.apply_env(env_of(&[])).unwrap();
        assert_eq!(cfg.metadata.tmdb_api_key, None);
    }

    #[test]
    fn validate_reports_all_problems() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config {
            watch: vec![
                Watch {
                    input: dir.path().join("missing"),
                    output: "/out".into(),
                    kind: Kind::Generic,
                    pattern: Some("(".into()),
                    format: None,
                    action: None,
                    conflict: None,
                },
                Watch {
                    input: dir.path().to_path_buf(),
                    output: dir.path().join("lib"),
                    kind: Kind::Auto,
                    pattern: None,
                    format: None,
                    action: None,
                    conflict: None,
                },
            ],
            ..Default::default()
        };
        let errs = cfg.validate().unwrap_err();
        assert_eq!(errs.0.len(), 3, "{errs}");
        assert!(Config::default().validate().is_err());
    }
}
