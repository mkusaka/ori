//! A recursive sync may inspect many manifests. Prepare replacements in
//! memory and lock every config before publishing the first one.
use super::{foreach, url};
use crate::{
    Context,
    config::{self, Matcher, Outcome, Request},
    rev_parse,
};
use fori_core::{Error, FileMode, HashKind, Lock, Result};
use fori_repo::Repository;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

type Edits = Vec<(Vec<u8>, Vec<u8>)>;

#[derive(Default)]
pub(super) struct Plan {
    pub(super) edits: BTreeMap<PathBuf, Edits>,
    pub messages: Vec<u8>,
    pub quiet: bool,
    pub recursive: bool,
}

impl Plan {
    pub(super) fn add<H: HashKind>(
        &mut self,
        ctx: &Context<'_>,
        path: &[u8],
        name: &[u8],
        raw: &[u8],
        base: Option<&[u8]>,
        depth: u8,
    ) -> Result<()> {
        if depth >= 32 {
            return Err(Error::invalid("submodule recursion too deep"));
        }
        let root = ctx.root()?;
        let value = if let Some(base) = base
            && (raw.starts_with(b"../") || raw.starts_with(b"./"))
        {
            url::relative(base, raw)?
        } else {
            url::resolve(ctx, raw)?.into_owned()
        };
        let key = [b"submodule.".as_slice(), name, b".url"].concat();
        let dir = super::mapping::directory(root, path)?;
        if !self.quiet {
            self.messages.extend_from_slice(b"Synchronizing submodule url for '");
            self.messages.extend_from_slice(&rev_parse::relative(&ctx.cwd, &dir));
            self.messages.extend_from_slice(b"'\n");
        }
        let edits = self.edits.entry(ctx.repo.layout.common_dir.join("config")).or_default();
        if foreach::populated(&ctx.repo, root, path, name)?.is_none() {
            edits.push((key, value));
            return Ok(());
        }
        let repo = Repository::discover_child(&dir, &ctx.overrides)?;
        let layout = &repo.layout;
        if layout.worktree.as_deref() != Some(&dir)
            || layout.format != H::FORMAT
            || layout.git_dir != layout.common_dir
            || Repository::resolve_child_git_dir(&dir)?.as_ref() != Some(&layout.git_dir)
        {
            return Err(Error::invalid("unexpected submodule repository"));
        }
        let remote = url::default_remote(&repo)?;
        if remote.is_empty() || remote.iter().any(u8::is_ascii_control) {
            return Err(Error::invalid("invalid submodule remote"));
        }
        let remote_key = [b"remote.".as_slice(), remote, b".url"].concat();
        let mut child_url = Vec::new();
        if (raw.starts_with(b"../") || raw.starts_with(b"./"))
            && !value.starts_with(b"/")
            && !value.split(|&b| b == b'/').next().is_some_and(|s| s.contains(&b':'))
        {
            for _ in path.split(|&b| b == b'/') {
                child_url.extend_from_slice(b"../");
            }
        }
        child_url.extend_from_slice(&value);
        edits.push((key, value));
        self.edits.entry(layout.git_dir.join("config")).or_default().push((remote_key, child_url.clone()));
        if self.recursive {
            let mut sink = std::io::sink();
            let child = Context {
                repo,
                cwd: ctx.cwd.clone(),
                out: &mut sink,
                optional_locks: false,
                overrides: ctx.overrides.clone(),
                git_dir: None,
                storage: Default::default(),
                author_env: None,
                paging: false,
            };
            self.visit::<H>(&child, &[], Some(&child_url), depth + 1)?;
        }
        Ok(())
    }

    pub(super) fn visit<H: HashKind>(
        &mut self,
        ctx: &Context<'_>,
        paths: &[std::ffi::OsString],
        base: Option<&[u8]>,
        depth: u8,
    ) -> Result<()> {
        let (snapshot, _) = crate::sparse_checkout::read_expanded::<H>(ctx)?;
        let manifest = super::mapping::load(ctx, &snapshot)?;
        let modules = super::mapping::by_path(&manifest)?;
        let mut selection = super::Selection::new(ctx, paths)?;
        for slot in snapshot.index.slots() {
            let e = snapshot.index.entry(slot)?;
            if !selection.selected(e.path)? || e.mode != 0o160000 {
                continue;
            }
            if e.stage != 0 {
                return Err(Error::unsupported("sync unmerged submodule"));
            }
            let Some(module) = modules.get(e.path) else { continue };
            if selection.active(ctx, module.name, e.path)? {
                self.add::<H>(ctx, e.path, module.name, module.url.unwrap_or_default(), base, depth)?;
            }
        }
        selection.finish()
    }

    pub(super) fn prepare(&self) -> Result<Vec<Lock>> {
        let mut locks = Vec::new();
        for (file, edits) in &self.edits {
            let mut lock = Lock::take(file, FileMode::Private)?;
            let (mut old, mode) = read(file)?;
            let mut new = Vec::new();
            for (key, value) in edits {
                new.clear();
                let req = Request::Pair { key, value: Some(value), matcher: Matcher::Any, all: false, append: false };
                if config::edit::rewrite(&old, req, &mut new)? != Outcome::Changed {
                    return Err(Error::invalid("multiple submodule configuration values"));
                }
                std::mem::swap(&mut old, &mut new);
            }
            lock.write_all(&old).map_err(|e| Error::io("write", file, e))?;
            lock.file().set_permissions(mode).map_err(|e| Error::io("chmod", file, e))?;
            locks.push(lock);
        }
        Ok(locks)
    }
}

pub(super) fn read(file: &Path) -> Result<(Vec<u8>, fs::Permissions)> {
    use rustix::fs::{Mode, OFlags, open};
    let fd = open(file, OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK, Mode::empty())
        .map_err(|e| Error::io("open", file, e.into()))?;
    let input = fs::File::from(fd);
    let meta = input.metadata().map_err(|e| Error::io("inspect", file, e))?;
    if !meta.is_file() {
        return Err(Error::invalid("expected regular repository config"));
    }
    let mut data = Vec::new();
    const LIMIT: u64 = 16 * 1024 * 1024;
    if input.take(LIMIT + 1).read_to_end(&mut data).map_err(|e| Error::io("read", file, e))? as u64 > LIMIT {
        return Err(Error::invalid("oversized repository config"));
    }
    Ok((data, meta.permissions()))
}
