//! Bind a replay plan to the mail and metadata that produced it. The outer
//! lock serializes our sessions, but not edits by hooks or another client.
use super::{Apply, Context, Error, Result, bad};
use crate::prune_packed::Stamp;
use std::{collections::HashMap, path::Path};

const METADATA: &[&str] = &[
    "applying",
    "apply-opt",
    "sign",
    "utf8",
    "messageid",
    "keep",
    "scissors",
    "quoted-cr",
    "quiet",
    "threeway",
    "abort-safety",
    "fori-unborn",
    "next",
    "last",
    "dirtyindex",
    "info",
    "msg",
    "patch",
    "author-script",
    "final-commit",
    "patch-merge-index",
];

#[derive(Default, PartialEq)]
pub(super) struct Inventory(HashMap<String, Stamp>);

fn changed() -> Error {
    Error::invalid("mail state changed during am")
}

impl Inventory {
    // Read-only display needs options, not an inventory of every message.
    pub(super) fn metadata(dir: &Path) -> Result<Self> {
        let mut files = HashMap::new();
        for &name in METADATA {
            if let Some(stamp) = Stamp::get(&dir.join(name))? {
                files.insert(name.to_owned(), stamp);
            }
        }
        Ok(Self(files))
    }

    pub(super) fn bind(&mut self, dir: &Path, last: usize) -> Result<()> {
        let all = Self::read(dir, last)?;
        if METADATA.iter().any(|&name| self.0.get(name) != all.0.get(name)) {
            return Err(changed());
        }
        *self = all;
        Ok(())
    }

    fn read(dir: &Path, last: usize) -> Result<Self> {
        let mut files = HashMap::new();
        let inspect = |e| Error::io("inspect am state", dir, e);
        for entry in dir.read_dir().map_err(inspect)? {
            let entry = entry.map_err(inspect)?;
            let name = entry.file_name().into_string().map_err(|_| bad())?;
            if name.ends_with(".lock") {
                return Err(fori_core::Reason::Locked(entry.path()).into());
            }
            if !METADATA.contains(&name.as_str()) {
                let n = crate::revision::number(name.as_bytes()).map_err(|_| bad())?;
                if n == 0 || n > super::super::MAX_LETTERS || last != 0 && n > last || name != format!("{n:04}") {
                    return Err(bad());
                }
            }
            files.insert(name, Stamp::get(&entry.path())?.ok_or_else(changed)?);
        }
        Ok(Self(files))
    }

    pub(super) fn verify(&self, dir: &Path, last: usize) -> Result<()> {
        if *self != Self::read(dir, last)? {
            return Err(changed());
        }
        Ok(())
    }

    fn check(&self, dir: &Path, name: &str) -> Result<()> {
        if Stamp::get(&dir.join(name))? != self.0.get(name).copied() {
            return Err(changed());
        }
        Ok(())
    }

    // Bounded per letter. Distant edits are checked when reached, and all
    // entries (including past messages) again after pinning for retirement.
    pub(super) fn active(&self, dir: &Path, next: usize) -> Result<()> {
        for name in METADATA {
            self.check(dir, name)?;
        }
        for n in [next, next + 1] {
            self.check(dir, &format!("{n:04}"))?;
        }
        Ok(())
    }

    pub(super) fn remember(&mut self, dir: &Path, name: &str) -> Result<()> {
        let version = Stamp::get(&dir.join(name))?.ok_or_else(changed)?;
        self.0.insert(name.to_owned(), version);
        Ok(())
    }

    pub(super) fn save(&mut self, ctx: &Context<'_>, name: &str, data: &[u8]) -> Result<()> {
        let journal = Apply::at(ctx);
        self.check(journal.path(), name)?;
        Apply::save(ctx, name, data)?;
        self.remember(journal.path(), name)
    }

    pub(super) fn merged(&mut self, stamp: Stamp) {
        self.0.insert("patch-merge-index".into(), stamp);
    }

    pub(super) fn advanced(&mut self) {
        self.0.remove("author-script");
        self.0.remove("final-commit");
    }
}
