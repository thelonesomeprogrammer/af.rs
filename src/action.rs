//! File operations: hardlink, move, copy, symlink and dry run, plus conflict policies.
//!
//! Every write goes to a temporary name in the destination directory first and is then renamed
//! into place, so a crash never leaves a half-written file under the final name.

use std::fs;
use std::io::{self, ErrorKind};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config::{Action, Conflict};

/// What actually happened to a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The operation was performed. `action` can differ from the requested one (for example
    /// hardlink falling back to copy). `replaced` is true if an existing file was overwritten.
    Done {
        action: Action,
        dst: PathBuf,
        replaced: bool,
    },
    /// Nothing was done, for the given reason.
    Skipped { dst: PathBuf, reason: SkipReason },
    /// Dry run: what would have been done.
    Planned {
        action: Action,
        dst: PathBuf,
        replaces: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Destination is already the same file (same inode) or the source itself.
    AlreadyInPlace,
    /// Destination exists and the policy is `skip`.
    Exists,
    /// Destination exists and is at least as large (`replace_if_larger`).
    NotLarger,
    /// The journal shows this exact source was already handled.
    AlreadyProcessed,
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SkipReason::AlreadyInPlace => "already in place",
            SkipReason::Exists => "destination exists",
            SkipReason::NotLarger => "destination exists and is not smaller",
            SkipReason::AlreadyProcessed => "already processed",
        })
    }
}

type LinkFn = fn(&Path, &Path) -> io::Result<()>;

/// Performs file operations. The low-level primitives are function pointers so tests can
/// simulate failures such as `EXDEV` (cross-device link).
#[derive(Debug, Clone)]
pub struct Executor {
    pub fallback_copy: bool,
    hard_link: LinkFn,
    rename: LinkFn,
}

impl Default for Executor {
    fn default() -> Self {
        Self::new(true)
    }
}

impl Executor {
    pub fn new(fallback_copy: bool) -> Self {
        Self {
            fallback_copy,
            hard_link: |a, b| fs::hard_link(a, b),
            rename: |a, b| fs::rename(a, b),
        }
    }

    #[doc(hidden)]
    pub fn with_primitives(mut self, hard_link: LinkFn, rename: LinkFn) -> Self {
        self.hard_link = hard_link;
        self.rename = rename;
        self
    }

    /// Apply `action` to put `src` at `dst`, resolving conflicts with `conflict`.
    pub fn execute(
        &self,
        src: &Path,
        dst: &Path,
        action: Action,
        conflict: Conflict,
    ) -> Result<Outcome> {
        let src_meta =
            fs::metadata(src).with_context(|| format!("cannot stat {}", src.display()))?;
        if !src_meta.is_file() {
            bail!("{} is not a regular file", src.display());
        }

        let mut dst = dst.to_path_buf();
        let mut replace = false;
        if let Ok(dmeta) = fs::symlink_metadata(&dst) {
            if same_file(&src_meta, &dst) {
                return Ok(Outcome::Skipped {
                    dst,
                    reason: SkipReason::AlreadyInPlace,
                });
            }
            if dmeta.is_dir() {
                bail!("destination {} is a directory", dst.display());
            }
            match conflict {
                Conflict::Skip => {
                    return Ok(Outcome::Skipped {
                        dst,
                        reason: SkipReason::Exists,
                    });
                }
                Conflict::Overwrite => replace = true,
                Conflict::ReplaceIfLarger => {
                    let dlen = fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
                    if src_meta.len() <= dlen {
                        return Ok(Outcome::Skipped {
                            dst,
                            reason: SkipReason::NotLarger,
                        });
                    }
                    replace = true;
                }
                Conflict::RenameSuffix => dst = free_name(&dst),
            }
        }

        if action == Action::Test {
            return Ok(Outcome::Planned {
                action,
                dst,
                replaces: replace,
            });
        }

        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create directory {}", parent.display()))?;
        }

        let done = match action {
            Action::Hardlink => self.hardlink(src, &dst)?,
            Action::Copy => {
                self.copy(src, &dst)?;
                Action::Copy
            }
            Action::Move => self.mv(src, &dst)?,
            Action::Symlink => {
                self.symlink(src, &dst)?;
                Action::Symlink
            }
            Action::Test => unreachable!(),
        };
        Ok(Outcome::Done {
            action: done,
            dst,
            replaced: replace,
        })
    }

    fn hardlink(&self, src: &Path, dst: &Path) -> Result<Action> {
        let tmp = tmp_name(dst);
        match (self.hard_link)(src, &tmp) {
            Ok(()) => {
                self.commit(&tmp, dst)?;
                Ok(Action::Hardlink)
            }
            Err(e) if is_cross_device(&e) && self.fallback_copy => {
                tracing::debug!(
                    "{} and {} are on different filesystems, copying",
                    src.display(),
                    dst.display()
                );
                self.copy(src, dst)?;
                Ok(Action::Copy)
            }
            Err(e) if is_cross_device(&e) => Err(e).with_context(|| {
                format!(
                    "cannot hardlink {} to {}: different filesystems (mount downloads and library \
                     as one volume, or set fallback_copy = true)",
                    src.display(),
                    dst.display()
                )
            }),
            Err(e) => Err(e)
                .with_context(|| format!("cannot hardlink {} to {}", src.display(), dst.display())),
        }
    }

    fn copy(&self, src: &Path, dst: &Path) -> Result<()> {
        let tmp = tmp_name(dst);
        let res = (|| -> io::Result<()> {
            fs::copy(src, &tmp)?;
            // Keep the modification time so the copy looks like the original.
            let mtime = fs::metadata(src)?.modified()?;
            fs::File::options()
                .write(true)
                .open(&tmp)?
                .set_modified(mtime)?;
            Ok(())
        })();
        if let Err(e) = res {
            let _ = fs::remove_file(&tmp);
            return Err(e)
                .with_context(|| format!("cannot copy {} to {}", src.display(), dst.display()));
        }
        self.commit(&tmp, dst)
    }

    fn mv(&self, src: &Path, dst: &Path) -> Result<Action> {
        match (self.rename)(src, dst) {
            Ok(()) => Ok(Action::Move),
            Err(e) if is_cross_device(&e) => {
                self.copy(src, dst)?;
                fs::remove_file(src).with_context(|| {
                    format!(
                        "copied to {} but cannot remove {}",
                        dst.display(),
                        src.display()
                    )
                })?;
                Ok(Action::Move)
            }
            Err(e) => Err(e)
                .with_context(|| format!("cannot move {} to {}", src.display(), dst.display())),
        }
    }

    fn symlink(&self, src: &Path, dst: &Path) -> Result<()> {
        let target = fs::canonicalize(src)?;
        let tmp = tmp_name(dst);
        std::os::unix::fs::symlink(&target, &tmp)
            .with_context(|| format!("cannot symlink {} to {}", dst.display(), target.display()))?;
        self.commit(&tmp, dst)
    }

    fn commit(&self, tmp: &Path, dst: &Path) -> Result<()> {
        (self.rename)(tmp, dst).map_err(|e| {
            let _ = fs::remove_file(tmp);
            anyhow::Error::new(e).context(format!("cannot rename into place: {}", dst.display()))
        })
    }
}

fn is_cross_device(e: &io::Error) -> bool {
    e.kind() == ErrorKind::CrossesDevices
}

fn same_file(src_meta: &fs::Metadata, dst: &Path) -> bool {
    fs::metadata(dst).is_ok_and(|d| d.dev() == src_meta.dev() && d.ino() == src_meta.ino())
}

/// Temporary sibling name for an in-progress write.
fn tmp_name(dst: &Path) -> PathBuf {
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    // Keep it under 255 bytes even for long names.
    let short: String = name.chars().take(100).collect();
    dst.with_file_name(format!(".{short}.afrs-{}.tmp", std::process::id()))
}

/// `name.ext`, then `name (1).ext`, `name (2).ext`, ..., returning the first that does not exist.
pub fn free_name(dst: &Path) -> PathBuf {
    let stem = dst
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = dst
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (1..)
        .map(|i| {
            dst.with_file_name(
                crate::template::cap_component(&format!("{stem} ({i})"), None) + &ext,
            )
        })
        .find(|p| fs::symlink_metadata(p).is_err())
        .expect("infinite iterator")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn setup() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("in/src.mkv");
        fs::create_dir_all(src.parent().unwrap()).unwrap();
        fs::write(&src, b"hello world").unwrap();
        (dir, src)
    }

    fn ex() -> Executor {
        Executor::new(true)
    }

    #[test]
    fn hardlink_shares_inode() {
        let (d, src) = setup();
        let dst = d.path().join("lib/a/b/dst.mkv");
        let out = ex()
            .execute(&src, &dst, Action::Hardlink, Conflict::Skip)
            .unwrap();
        assert_eq!(
            out,
            Outcome::Done {
                action: Action::Hardlink,
                dst: dst.clone(),
                replaced: false
            }
        );
        assert_eq!(
            fs::metadata(&src).unwrap().ino(),
            fs::metadata(&dst).unwrap().ino()
        );
        assert_eq!(fs::metadata(&src).unwrap().nlink(), 2);
        // No temp files are left behind.
        assert_eq!(fs::read_dir(dst.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn hardlink_again_is_already_in_place() {
        let (d, src) = setup();
        let dst = d.path().join("lib/dst.mkv");
        ex().execute(&src, &dst, Action::Hardlink, Conflict::Overwrite)
            .unwrap();
        let out = ex()
            .execute(&src, &dst, Action::Hardlink, Conflict::Overwrite)
            .unwrap();
        assert!(matches!(
            out,
            Outcome::Skipped {
                reason: SkipReason::AlreadyInPlace,
                ..
            }
        ));
    }

    #[test]
    fn move_removes_source() {
        let (d, src) = setup();
        let dst = d.path().join("lib/dst.mkv");
        ex().execute(&src, &dst, Action::Move, Conflict::Skip)
            .unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read(&dst).unwrap(), b"hello world");
    }

    #[test]
    fn copy_is_independent_and_keeps_mtime() {
        let (d, src) = setup();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        fs::File::options()
            .write(true)
            .open(&src)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let dst = d.path().join("lib/dst.mkv");
        ex().execute(&src, &dst, Action::Copy, Conflict::Skip)
            .unwrap();
        assert_ne!(
            fs::metadata(&src).unwrap().ino(),
            fs::metadata(&dst).unwrap().ino()
        );
        assert_eq!(fs::metadata(&dst).unwrap().modified().unwrap(), old);
        assert_eq!(fs::read(&dst).unwrap(), b"hello world");
    }

    #[test]
    fn symlink_resolves_to_source() {
        let (d, src) = setup();
        let dst = d.path().join("lib/dst.mkv");
        ex().execute(&src, &dst, Action::Symlink, Conflict::Skip)
            .unwrap();
        assert!(fs::symlink_metadata(&dst).unwrap().file_type().is_symlink());
        assert_eq!(
            fs::canonicalize(&dst).unwrap(),
            fs::canonicalize(&src).unwrap()
        );
        assert_eq!(fs::read(&dst).unwrap(), b"hello world");
    }

    #[test]
    fn dry_run_changes_nothing() {
        let (d, src) = setup();
        let dst = d.path().join("lib/dst.mkv");
        let out = ex()
            .execute(&src, &dst, Action::Test, Conflict::Skip)
            .unwrap();
        assert_eq!(
            out,
            Outcome::Planned {
                action: Action::Test,
                dst,
                replaces: false
            }
        );
        assert!(!d.path().join("lib").exists());
        assert_eq!(fs::metadata(&src).unwrap().nlink(), 1);
    }

    #[test]
    fn exdev_falls_back_to_copy() {
        let (d, src) = setup();
        let dst = d.path().join("lib/dst.mkv");
        let exdev: LinkFn = |_, _| Err(io::Error::from(ErrorKind::CrossesDevices));
        let e = Executor::new(true).with_primitives(exdev, |a, b| fs::rename(a, b));
        let out = e
            .execute(&src, &dst, Action::Hardlink, Conflict::Skip)
            .unwrap();
        assert!(
            matches!(
                out,
                Outcome::Done {
                    action: Action::Copy,
                    ..
                }
            ),
            "{out:?}"
        );
        assert_eq!(fs::read(&dst).unwrap(), b"hello world");

        let e = Executor::new(false).with_primitives(exdev, |a, b| fs::rename(a, b));
        let err = e
            .execute(
                &src,
                &d.path().join("lib/x.mkv"),
                Action::Hardlink,
                Conflict::Skip,
            )
            .unwrap_err();
        assert!(
            format!("{err:#}").contains("different filesystems"),
            "{err:#}"
        );
    }

    #[test]
    fn exdev_move_copies_then_removes() {
        let (d, src) = setup();
        let dst = d.path().join("lib/dst.mkv");
        // Only the src -> dst rename crosses devices; temp-file renames inside lib/ work.
        let rename: LinkFn = |a, b| {
            if a.to_string_lossy().contains("/in/") {
                Err(io::Error::from(ErrorKind::CrossesDevices))
            } else {
                fs::rename(a, b)
            }
        };
        let e = Executor::new(true).with_primitives(|a, b| fs::hard_link(a, b), rename);
        e.execute(&src, &dst, Action::Move, Conflict::Skip).unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read(&dst).unwrap(), b"hello world");
    }

    #[test]
    fn conflict_skip() {
        let (d, src) = setup();
        let dst = d.path().join("dst.mkv");
        fs::write(&dst, b"old").unwrap();
        let out = ex()
            .execute(&src, &dst, Action::Copy, Conflict::Skip)
            .unwrap();
        assert!(matches!(
            out,
            Outcome::Skipped {
                reason: SkipReason::Exists,
                ..
            }
        ));
        assert_eq!(fs::read(&dst).unwrap(), b"old");
    }

    #[test]
    fn conflict_overwrite() {
        let (d, src) = setup();
        let dst = d.path().join("dst.mkv");
        fs::write(&dst, b"old").unwrap();
        let out = ex()
            .execute(&src, &dst, Action::Hardlink, Conflict::Overwrite)
            .unwrap();
        assert!(matches!(out, Outcome::Done { replaced: true, .. }));
        assert_eq!(fs::read(&dst).unwrap(), b"hello world");
    }

    #[test]
    fn conflict_rename_suffix() {
        let (d, src) = setup();
        let dst = d.path().join("dst.mkv");
        fs::write(&dst, b"old").unwrap();
        fs::write(d.path().join("dst (1).mkv"), b"old1").unwrap();
        let out = ex()
            .execute(&src, &dst, Action::Copy, Conflict::RenameSuffix)
            .unwrap();
        let want = d.path().join("dst (2).mkv");
        assert_eq!(
            out,
            Outcome::Done {
                action: Action::Copy,
                dst: want.clone(),
                replaced: false
            }
        );
        assert_eq!(fs::read(&want).unwrap(), b"hello world");
        assert_eq!(fs::read(&dst).unwrap(), b"old");
    }

    #[test]
    fn conflict_replace_if_larger() {
        let (d, src) = setup();
        let dst = d.path().join("dst.mkv");
        fs::write(&dst, b"a much longer existing file").unwrap();
        let out = ex()
            .execute(&src, &dst, Action::Copy, Conflict::ReplaceIfLarger)
            .unwrap();
        assert!(matches!(
            out,
            Outcome::Skipped {
                reason: SkipReason::NotLarger,
                ..
            }
        ));

        fs::write(&dst, b"tiny").unwrap();
        let out = ex()
            .execute(&src, &dst, Action::Copy, Conflict::ReplaceIfLarger)
            .unwrap();
        assert!(matches!(out, Outcome::Done { replaced: true, .. }));
        assert_eq!(fs::read(&dst).unwrap(), b"hello world");
    }

    #[test]
    fn dry_run_reports_conflict_resolution() {
        let (d, src) = setup();
        let dst = d.path().join("dst.mkv");
        fs::write(&dst, b"old").unwrap();
        let out = ex()
            .execute(&src, &dst, Action::Test, Conflict::RenameSuffix)
            .unwrap();
        assert_eq!(
            out,
            Outcome::Planned {
                action: Action::Test,
                dst: d.path().join("dst (1).mkv"),
                replaces: false
            }
        );
        let out = ex()
            .execute(&src, &dst, Action::Test, Conflict::Overwrite)
            .unwrap();
        assert!(matches!(out, Outcome::Planned { replaces: true, .. }));
        assert_eq!(fs::read(&dst).unwrap(), b"old");
    }

    #[test]
    fn source_must_be_a_file() {
        let (d, _src) = setup();
        assert!(
            ex().execute(
                &d.path().join("in"),
                &d.path().join("x"),
                Action::Copy,
                Conflict::Skip
            )
            .is_err()
        );
        assert!(
            ex().execute(
                &d.path().join("nope"),
                &d.path().join("x"),
                Action::Copy,
                Conflict::Skip
            )
            .is_err()
        );
    }
}
