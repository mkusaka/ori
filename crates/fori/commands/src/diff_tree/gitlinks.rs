use super::{Command, Options, queue::Pair};
use crate::status::submodules::Ignore;
use fori_core::{Error, HashKind, Id, Result};
use fori_repo::{Config, Repository, Scope, Source};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

pub(super) struct Links<'a> {
    repo: &'a Repository,
    overrides: &'a [OsString],
    command: Command,
    modules: Option<Config>,
}

impl<'a> Links<'a> {
    pub(super) fn new(repo: &'a Repository, overrides: &'a [OsString], command: Command) -> Self {
        Self { repo, overrides, command, modules: None }
    }

    pub(super) fn policy(&mut self, path: &[u8], opts: &Options) -> Result<Ignore> {
        if let Some(value) = opts.ignore_submodules {
            return Ok(value);
        }
        let config = &self.repo.config;
        let modules = match &self.modules {
            Some(value) => value,
            None => {
                let mut value = Config::default();
                if let Some(root) = &self.repo.layout.worktree {
                    let file = root.join(".gitmodules");
                    if file.symlink_metadata().is_ok_and(|s| s.is_file()) {
                        let bytes = std::fs::read(&file).map_err(|e| Error::io("read .gitmodules", &file, e))?;
                        value.parse(Source { scope: Scope::Local, file: Some(file) }, &bytes)?;
                    }
                }
                self.modules.insert(value)
            }
        };
        let entries = || config.entries().rev().chain(modules.entries().rev());
        if let Some(name) = entries().find_map(|(_, key, v)| {
            let name = key.strip_prefix(b"submodule.")?.strip_suffix(b".path")?;
            (v == Some(path)).then_some(name)
        }) && let Some(ignore) = entries().find_map(|(_, key, v)| {
            let n = key.strip_prefix(b"submodule.")?.strip_suffix(b".ignore")?;
            (n == name).then_some(v).flatten()
        }) {
            return Ignore::parse(ignore);
        }
        if self.command == Command::Diff
            && let Some(value) = config.get("diff.ignoresubmodules")
        {
            return Ignore::parse(value);
        }
        Ok(Ignore::Untracked)
    }

    fn child<'b>(&self, path: &[u8], sink: &'b mut std::io::Sink) -> Result<Option<crate::Context<'b>>> {
        let Some(root) = self.repo.layout.worktree.as_deref() else { return Ok(None) };
        let cwd = root.join(std::ffi::OsStr::from_bytes(path));
        if !cwd.join(".git").try_exists().map_err(|e| Error::io("inspect submodule", &cwd, e))? {
            return Ok(None);
        }
        if cwd.components().count() > 128 {
            return Err(Error::unsupported("submodule depth"));
        }
        let mut repo = Repository::discover_child(&cwd, self.overrides)?;
        if repo.layout.format != self.repo.layout.format || repo.layout.worktree.as_ref() != Some(&cwd) {
            return Err(Error::unsupported("submodule layout"));
        }
        repo.optional_locks = false;
        Ok(Some(crate::Context {
            repo,
            cwd,
            overrides: self.overrides.to_vec(),
            optional_locks: false,
            git_dir: None,
            out: sink,
            storage: Default::default(),
            author_env: None,
            paging: false,
        }))
    }

    pub(super) fn inspect<H: HashKind>(&self, path: &[u8], ignore: Ignore) -> Result<Option<(Id<H>, [u8; 2])>> {
        use fori_work::Untracked;
        let mut sink = std::io::sink();
        let Some(ctx) = self.child(path, &mut sink)? else { return Ok(None) };
        let Some(head) = crate::revision::head::<H>(&ctx.repo.layout)?.id else { return Ok(None) };
        if ignore == Ignore::Dirty {
            return Ok(Some((head, *b"..")));
        }
        let store = ctx.objects::<H>()?;
        let base = crate::ls_files::snapshot(&ctx.repo)?;
        let mut modified = b'.';
        crate::stage::changes(&store, Some(head), &base.index, false, |_| {
            modified = b'M';
            Ok(())
        })?;
        let listing = if ignore == Ignore::Untracked { Untracked::No } else { Untracked::Normal };
        let mut monitor = crate::monitor::query(&ctx.repo, &base)?;
        let scan = if monitor.active {
            monitor.scan(&ctx.repo, &base, listing)?
        } else {
            fori_work::scan(&ctx.repo, &base.index, listing)?
        };
        crate::status::refresh(&ctx, &base, &store, &scan, listing, |_, _, _, _| modified = b'M')?;
        let untracked = if scan.untracked.iter().next().is_some() { b'U' } else { b'.' };
        Ok(Some((head, [modified, untracked])))
    }

    pub(super) fn patch<H: HashKind>(&self, path: &[u8], pair: &Pair<H>, out: &mut Vec<u8>) -> Result<()> {
        for (flag, label) in [(b'U', b"untracked".as_slice()), (b'M', b"modified")] {
            if pair.dirty.contains(&flag) {
                out.extend_from_slice(b"Submodule ");
                out.extend_from_slice(path);
                out.extend_from_slice(b" contains ");
                out.extend_from_slice(label);
                out.extend_from_slice(b" content\n");
            }
        }
        let (old, new) = (pair.old.id, pair.new.id);
        if old == new {
            return Ok(());
        }
        out.extend_from_slice(b"Submodule ");
        out.extend_from_slice(path);
        out.push(b' ');
        let mut sink = std::io::sink();
        let child = self.child(path, &mut sink)?;
        let store = child.as_ref().map(|ctx| ctx.objects::<H>()).transpose()?;
        let mut widths = [7; 2];
        if let Some(store) = &store {
            let minimum = crate::revision::minimum(&self.repo.config, store)?;
            store.abbreviations(&[old, new], minimum, &mut widths)?;
        }
        let (mut ff, mut rewind) = (false, false);
        let mut messages = Vec::new();
        let description: &[u8] = if old.is_null() {
            b" (new submodule)\n".as_slice()
        } else if new.is_null() {
            b" (submodule deleted)\n"
        } else if let (Some(ctx), Some(store)) = (&child, &store)
            && store.header(&old).is_ok()
            && store.header(&new).is_ok()
        {
            let mut history = crate::ranges::history(ctx, store)?;
            ff = history.is_ancestor(old, new)?;
            rewind = !ff && history.is_ancestor(new, old)?;
            for (tip, exclude, marker) in [(old, new, b'<'), (new, old, b'>')] {
                if marker == b'<' && ff || marker == b'>' && rewind {
                    continue;
                }
                let mut walk = history.excluding(
                    &[tip],
                    &[exclude],
                    fori_history::Options { first_parent: true, ..Default::default() },
                )?;
                let mut page = fori_history::Page::default();
                while walk.read_page(fori_history::Need::Bodies, 32, &mut page)? {
                    for (_, bytes) in page.bodies() {
                        let msg = fori_history::Commit::<H>::parse(bytes)?.message();
                        messages.extend_from_slice(&[b' ', b' ', marker, b' ']);
                        messages.extend_from_slice(msg.split(|&c| c == b'\n').next().unwrap_or_default());
                        messages.push(b'\n');
                    }
                }
            }
            if rewind { b" (rewind):\n" } else { b":\n" }
        } else {
            b" (commits not present)\n"
        };
        let [left, right] = widths;
        out.extend_from_slice(old.hex().as_bytes().get(..left).ok_or_else(|| Error::invalid("gitlink width"))?);
        out.extend_from_slice(if ff || rewind { b".." } else { b"..." });
        out.extend_from_slice(new.hex().as_bytes().get(..right).ok_or_else(|| Error::invalid("gitlink width"))?);
        out.extend_from_slice(description);
        out.extend_from_slice(&messages);
        Ok(())
    }
}
