//! Remember the mail session across reference, checkout and rewrite hooks.
use super::{Apply, Context, state};
use crate::prune_packed::Stamp;
use fori_core::{Error, Result};
use std::{collections::BTreeMap, fs, os::unix::fs::MetadataExt, path::Path};

#[derive(PartialEq, Eq)]
pub(in crate::sequence::rebase) struct Journal<'a> {
    dir: &'a Path,
    identity: (u64, u64),
    files: BTreeMap<String, Stamp>,
}

fn changed() -> Error {
    Error::invalid("apply rebase state changed; inspect HEAD and the journal before retrying")
}

fn identity(dir: &Path) -> Result<(u64, u64)> {
    let meta = dir.symlink_metadata().map_err(|e| Error::io("inspect", dir, e))?;
    if !meta.is_dir() {
        return Err(changed());
    }
    Ok((meta.dev(), meta.ino()))
}

impl<'a> Journal<'a> {
    pub(in crate::sequence::rebase) fn read(dir: &'a Path) -> Result<Self> {
        let mut journal = Self { dir, identity: identity(dir)?, files: BTreeMap::new() };
        let inspect = |e| Error::io("inspect", dir, e);
        for entry in fs::read_dir(dir).map_err(inspect)? {
            let entry = entry.map_err(inspect)?;
            let name = entry.file_name().into_string().map_err(|_| changed())?;
            let stamp = Stamp::get(&entry.path())?.ok_or_else(changed)?;
            journal.files.insert(name, stamp);
        }
        Ok(journal)
    }

    pub(in crate::sequence::rebase) fn opening(dir: &'a Path, saved: bool) -> Result<Self> {
        let journal = Self::read(dir)?;
        if journal.files.len() != usize::from(saved) || saved != journal.files.contains_key("autostash") {
            return Err(changed());
        }
        Ok(journal)
    }

    pub(in crate::sequence::rebase) fn verify(&self) -> Result<()> {
        if Self::read(self.dir)? != *self {
            return Err(changed());
        }
        Ok(())
    }

    pub(super) fn initial(&self, last: &[u8]) -> bool {
        let count = self.files.len().saturating_sub(Self::HEADER.len() - 1);
        (1..=9999).contains(&count)
            && (last.is_empty() || last == format!("{count}\n").as_bytes())
            && self.series(count)
    }

    const HEADER: [&'static str; 17] = [
        "head-name",
        "orig-head",
        "onto",
        "abort-safety",
        "next",
        "last",
        "rebasing",
        "apply-opt",
        "quiet",
        "keep",
        "messageid",
        "quoted-cr",
        "scissors",
        "sign",
        "threeway",
        "utf8",
        "0001",
    ];
    fn series(&self, count: usize) -> bool {
        Self::HEADER.iter().all(|&key| self.files.contains_key(key))
            && (2..=count).all(|n| self.files.contains_key(&format!("{n:04}")))
    }

    pub(super) fn partial(&self, count: usize) -> bool {
        let draft = ["patch", "patch-merge-index", "rewritten", "original-commit", "author-script", "final-commit"];
        let required =
            Self::HEADER.iter().filter(|&&name| !matches!(name, "onto" | "orig-head") || self.files.contains_key(name));
        let mut expected = 0;
        for &name in required.chain(&draft) {
            if !self.files.contains_key(name) {
                return false;
            }
            expected += 1;
        }
        self.files.len() == expected + count - 1 && (2..=count).all(|n| self.files.contains_key(&format!("{n:04}")))
    }

    pub(super) fn interrupted(&self, count: usize) -> bool {
        let required = ["patch", "patch-merge-index", "rewritten"];
        let drafts = ["author-script", "final-commit", "original-commit"];
        let extra = drafts.iter().filter(|&&key| self.files.contains_key(key)).count();
        self.files.len() == Self::HEADER.len() - 1 + count + required.len() + extra
            && required.iter().all(|&key| self.files.contains_key(key))
            && self.series(count)
    }

    pub(super) fn verify_mapping_lock(&self) -> Result<()> {
        let mut now = Self::read(self.dir)?;
        if now.files.remove("rewritten.lock").is_none() || now != *self {
            return Err(changed());
        }
        Ok(())
    }

    fn check(&self, name: &str) -> Result<()> {
        if Stamp::get(&self.dir.join(name))? != self.files.get(name).copied() {
            return Err(changed());
        }
        Ok(())
    }

    // Only the active draft and boundary mails per step; rescan the whole series only at finish.
    pub(super) fn current(&self, number: usize) -> Result<()> {
        if identity(self.dir)? != self.identity {
            return Err(changed());
        }
        for key in [
            "next",
            "last",
            "abort-safety",
            "original-commit",
            "author-script",
            "final-commit",
            "rewritten",
            "head-name",
            "orig-head",
            "onto",
            "patch",
            "patch-merge-index",
            "autostash",
        ] {
            self.check(key)?;
        }
        self.check(&format!("{number:04}"))?;
        self.check(&format!("{:04}", number.saturating_add(1)))
    }

    pub(super) fn save(&mut self, ctx: &Context<'_>, name: &str, data: &[u8]) -> Result<()> {
        if identity(self.dir)? != self.identity {
            return Err(changed());
        }
        self.check(name)?;
        Apply::save(ctx, name, data)?;
        let stamp = Stamp::get(&self.dir.join(name))?.ok_or_else(changed)?;
        self.files.insert(name.to_owned(), stamp);
        Ok(())
    }

    pub(super) fn discard(&mut self, ctx: &Context<'_>, name: &str) -> Result<()> {
        if identity(self.dir)? != self.identity {
            return Err(changed());
        }
        self.check(name)?;
        if self.files.remove(name).is_some() {
            state::discard(ctx, &format!("rebase-apply/{name}"))?;
        }
        Ok(())
    }
}
