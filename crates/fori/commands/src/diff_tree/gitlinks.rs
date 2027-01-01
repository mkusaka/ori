use super::{Command, Options, queue::Pair};
use crate::{status::submodules::Ignore, submodule::children::context as child_context};
use fori_core::{Error, HashKind, Id, Result};
use fori_repo::{Config, Repository, Scope, Source};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

pub(super) struct ChildRefresh<H: HashKind> {
    repo: Repository,
    cwd: std::path::PathBuf,
    base: crate::stage::Snapshot<H>,
    updates: crate::working::Updates<H>,
    verify: bool,
}

impl<H: HashKind> ChildRefresh<H> {
    pub(super) fn publish(self, overrides: &[OsString]) -> Result<()> {
        let mut sink = std::io::sink();
        let mut ctx = child_context(self.repo, self.cwd, overrides, &mut sink);
        ctx.optional_locks = true;
        ctx.repo.optional_locks = true;
        if let Some(lock) = crate::working::LockedIndex::optional(&ctx, self.base) {
            let checked =
                if self.verify { lock.check(&ctx, self.updates)? } else { lock.check_observed(&ctx, self.updates)? };
            checked.refresh(&ctx)?;
        }
        Ok(())
    }
}

pub(super) struct Links<'a> {
    repo: &'a Repository,
    overrides: &'a [OsString],
    command: Command,
    modules: Option<Config>,
    refresh_children: bool,
}

impl<'a> Links<'a> {
    pub(super) fn new(repo: &'a Repository, overrides: &'a [OsString], command: Command) -> Self {
        Self { repo, overrides, command, modules: None, refresh_children: repo.optional_locks }
    }

    pub(super) fn check_index<H: HashKind>(&mut self, index: &fori_index::Image<H>) -> Result<()> {
        // Conflict markers are not configuration. Keep repository overrides active.
        for slot in index.conflicts() {
            match index.path(slot)?.cmp(b".gitmodules") {
                std::cmp::Ordering::Less => continue,
                std::cmp::Ordering::Equal => {
                    self.modules = Some(Config::default());
                    // A conflicted mapping cannot authorize optional child index writes.
                    self.refresh_children = false;
                }
                std::cmp::Ordering::Greater => (),
            }
            break;
        }
        Ok(())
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
        match cwd.symlink_metadata() {
            Ok(meta) if !meta.is_dir() => return Ok(None),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
                return Ok(None);
            }
            Err(e) => return Err(Error::io("inspect submodule", &cwd, e)),
            _ => (),
        }
        if !cwd.join(".git").try_exists().map_err(|e| Error::io("inspect submodule", &cwd, e))? {
            return Ok(None);
        }
        if cwd.components().count() > 128 {
            return Err(Error::unsupported("submodule depth"));
        }
        use crate::submodule::children::{Check, Child};
        let mut child =
            Child::open(&cwd, self.repo.layout.format, self.overrides, Check::Worktree("submodule layout"))?;
        child.repo.optional_locks = false;
        Ok(Some(child.context(cwd, sink)))
    }

    pub(super) fn inspect<H: HashKind>(
        &self,
        path: &[u8],
        ignore: Ignore,
        opts: &Options,
        pending: &mut Vec<ChildRefresh<H>>,
    ) -> Result<Option<(Id<H>, [u8; 2])>> {
        use fori_work::Untracked;
        let mut sink = std::io::sink();
        let Some(ctx) = self.child(path, &mut sink)? else { return Ok(None) };
        // Only defer the external-location refusal, never a layout or mapping
        // error. The read-only scan must not start helpers or descend again.
        let mut denied = None;
        if self.refresh_children
            && ignore != Ignore::Dirty
            && let Err(err) = crate::submodule::children::check_refresh(self.repo, &ctx.repo, path)
        {
            if !matches!(err.reason(), fori_core::Reason::Unsupported(s) if s == "external submodule refresh")
                || self.command != Command::Diff
                || opts.submodule != super::options::Submodule::Short
                || opts.drivers.is_some()
                || crate::submodule::children::partial(&ctx.repo)
                || ctx
                    .repo
                    .config
                    .entries()
                    .any(|(_, key, _)| matches!(key, b"core.fsmonitor" | b"fori.watch") || key.starts_with(b"filter."))
            {
                return Err(err);
            }
            denied = Some(err);
        }
        let Some(head) = crate::revision::head::<H>(&ctx.repo.layout)?.id else { return denied.map_or(Ok(None), Err) };
        if ignore == Ignore::Dirty {
            return Ok(Some((head, *b"..")));
        }
        let store = ctx.objects::<H>()?;
        let base = crate::ls_files::snapshot(&ctx.repo)?;
        if denied.is_some() {
            for slot in base.index.slots() {
                if base.index.entry(slot)?.mode == 0o160000 {
                    return Err(Error::unsupported("nested external submodule scan"));
                }
            }
        }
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
        let verify = opts.verify_worktree;
        let updates =
            crate::status::refresh(&ctx, &base, &store, &scan, listing, !verify, |_, _, _, _| modified = b'M')?;
        let untracked = if scan.untracked.iter().next().is_some() { b'U' } else { b'.' };
        // The child status invoked by diff also refreshes its index, including
        // marking stat-identical dirty files racy. Do not lock during inspection.
        if self.refresh_children && !updates.is_empty() && crate::working::check_write_config(&ctx).is_ok() {
            if let Some(err) = denied {
                return Err(err);
            }
            pending.push(ChildRefresh { repo: ctx.repo, cwd: ctx.cwd, base, updates, verify });
        }
        Ok(Some((head, [modified, untracked])))
    }

    pub(super) fn patch<H: HashKind>(
        &self,
        path: &[u8],
        pair: &Pair<H>,
        opts: &Options,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let inline = opts.submodule == super::options::Submodule::Diff;
        let mut sink = std::io::sink();
        let mut retained_out = std::io::sink();
        let child = match self.child(path, &mut sink)? {
            Some(child) => Some(child),
            None => crate::submodule::children::retained::<H>(self.repo, path, self.overrides)?.map(|repo| {
                let cwd = repo.layout.git_dir.clone();
                child_context(repo, cwd, self.overrides, &mut retained_out)
            }),
        };
        let available = self.header(path, pair, opts, child.as_ref(), out)?;
        if !inline || !available || pair.old.id == pair.new.id && !pair.dirty.contains(&b'M') {
            return Ok(());
        }
        if opts.submodule_prefix.iter().filter(|&&b| b == b'/').count() >= 32 {
            return Err(Error::unsupported("deep inline submodule diff"));
        }
        let Some(mut child) = child else {
            return Err(Error::unsupported("inline diff of absent submodule"));
        };
        let colour = if opts.colour.enabled() { "--color=always" } else { "--no-color" };
        let (mut nested, _, paths) = Options::parse(&child, &[colour.into()], Command::Diff)?;
        let (src, dst) =
            if opts.reverse { (&opts.destination, &opts.source) } else { (&opts.source, &opts.destination) };
        nested.source.clone_from(src);
        nested.destination.clone_from(dst);
        nested.submodule = super::options::Submodule::Diff;
        nested.submodule_prefix.extend_from_slice(&opts.submodule_prefix);
        nested.submodule_prefix.extend_from_slice(path);
        nested.submodule_prefix.push(b'/');
        let (a, b) = opts.prefixes.unwrap_or((b"a/", b"b/"));
        nested.prefixes = Some(if opts.reverse { (b, a) } else { (a, b) });
        let empty = fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?;
        let ids = [pair.old.id, pair.new.id].map(|id| if id.is_null() { empty.hex() } else { id.hex() });
        let [old, new] = ids.each_ref().map(|id| id.as_bytes());
        let both = [old, new];
        let args = if pair.dirty.contains(&b'M') { std::slice::from_ref(&old) } else { &both };
        super::compare::<H>(&mut child, Command::Diff, &nested, args, &paths, Some(out))?;
        Ok(())
    }

    fn header<H: HashKind>(
        &self,
        path: &[u8],
        pair: &Pair<H>,
        opts: &Options,
        child: Option<&crate::Context<'_>>,
        out: &mut Vec<u8>,
    ) -> Result<bool> {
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
            return Ok(true);
        }
        out.extend_from_slice(b"Submodule ");
        out.extend_from_slice(path);
        out.push(b' ');
        let store = child.map(|ctx| ctx.objects::<H>()).transpose()?;
        let available = store.as_ref().is_some_and(|store| {
            [old, new]
                .into_iter()
                .all(|id| id.is_null() || matches!(store.header(&id), Ok((fori_core::ObjectKind::Commit, _))))
        });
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
        } else if let (Some(ctx), Some(store)) = (child, &store)
            && available
        {
            let mut history = crate::ranges::history(ctx, store)?;
            ff = history.is_ancestor(old, new)?;
            rewind = !ff && history.is_ancestor(new, old)?;
            let config = &self.repo.config;
            let encoding = crate::log::Encoding::parse(
                config.get("i18n.logoutputencoding").or_else(|| config.get("i18n.commitencoding")).unwrap_or(b"UTF-8"),
            )?;
            let mut converted = Vec::new();
            let mut rows = Vec::new();
            let inline = opts.submodule == super::options::Submodule::Diff;
            for (tip, exclude, marker) in [(old, new, b'<'), (new, old, b'>')] {
                if inline || marker == b'<' && ff || marker == b'>' && rewind {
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
                        let commit = fori_history::Commit::<H>::parse(bytes)?;
                        let bytes = encoding.convert(commit.encoding(), bytes, &mut converted)?;
                        let msg = fori_history::Commit::<H>::parse(bytes)?.message();
                        let start = messages.len();
                        let colour = if marker == b'<' {
                            opts.colour.slot("old", b"\x1b[31m")
                        } else {
                            opts.colour.slot("new", b"\x1b[32m")
                        };
                        messages.extend_from_slice(colour);
                        messages.extend_from_slice(&[b' ', b' ', marker, b' ']);
                        messages.extend_from_slice(msg.split(|&c| c == b'\n').next().unwrap_or_default());
                        messages.extend_from_slice(opts.colour.reset());
                        messages.push(b'\n');
                        if !ff && !rewind {
                            rows.push((std::cmp::Reverse(commit.time), start..messages.len()));
                        }
                    }
                }
            }
            if !rows.is_empty() {
                rows.sort_by_key(|(time, _)| *time);
                let mut ordered = Vec::with_capacity(messages.len());
                for (_, range) in rows {
                    ordered
                        .extend_from_slice(messages.get(range).ok_or_else(|| Error::corrupt("submodule log range"))?);
                }
                messages = ordered;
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
        Ok(available)
    }
}
