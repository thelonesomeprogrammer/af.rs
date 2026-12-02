//! Helpers shared by the integration tests.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A temporary input folder, library and config directory.
pub struct Sandbox {
    pub dir: tempfile::TempDir,
}

impl Sandbox {
    pub fn new() -> Self {
        let s = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(s.input()).unwrap();
        fs::create_dir_all(s.root().join("config")).unwrap();
        s
    }
    pub fn root(&self) -> &Path {
        self.dir.path()
    }
    pub fn input(&self) -> PathBuf {
        self.root().join("downloads")
    }
    pub fn output(&self) -> PathBuf {
        self.root().join("library")
    }
    pub fn journal(&self) -> PathBuf {
        self.root().join("config/journal.jsonl")
    }
    /// The database folder (default: `afrs.db` next to the journal).
    pub fn database(&self) -> PathBuf {
        self.root().join("config/afrs.db")
    }
    /// Active journal entries saved in the database (the database must not be in use).
    pub fn journal_len(&self) -> usize {
        if !self.database().exists() {
            return 0;
        }
        let store = std::sync::Arc::new(afrs::store::Store::open(&self.database()).unwrap());
        afrs::journal::Journal::open(store, false)
            .unwrap()
            .entries()
            .len()
    }
    pub fn config_path(&self) -> PathBuf {
        self.root().join("config/af.toml")
    }
    /// Write a config whose [general] section points the journal and cache into the sandbox.
    /// `rest` is appended verbatim, with `$IN` and `$OUT` substituted.
    pub fn write_config(&self, general: &str, rest: &str) {
        let text = format!(
            "[general]\nsettle_secs = 0\njournal = {:?}\ncache_dir = {:?}\nreview_file = {:?}\n{general}\n{}",
            self.journal(),
            self.root().join("config/cache"),
            self.root().join("config/review.json"),
            rest.replace("$IN", &self.input().display().to_string())
                .replace("$OUT", &self.output().display().to_string()),
        );
        fs::write(self.config_path(), text).unwrap();
    }
    pub fn file(&self, rel: &str, content: &[u8]) -> PathBuf {
        let p = self.input().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, content).unwrap();
        p
    }
    pub fn afrs(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_afrs"))
            .arg("-c")
            .arg(self.config_path())
            .args(args)
            .env_remove("AF_CONFIG")
            .env_remove("AF_INPUT")
            .env_remove("AF_OUTPUT")
            .env_remove("AF_ACTION")
            .env_remove("AF_TMDB_API_KEY")
            .output()
            .expect("run afrs")
    }
    /// All files under the library, relative and sorted.
    pub fn library(&self) -> Vec<String> {
        let mut out = Vec::new();
        walk(&self.output(), &self.output(), &mut out);
        out.sort();
        out
    }
}

fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(base, &p, out);
        } else {
            out.push(p.strip_prefix(base).unwrap().display().to_string());
        }
    }
}

pub fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

pub fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[track_caller]
pub fn assert_ok(o: &Output) {
    assert!(
        o.status.success(),
        "afrs failed\nstdout:\n{}\nstderr:\n{}",
        stdout(o),
        stderr(o)
    );
}
