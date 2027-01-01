//! Worktree registrations live in the common directory. Read HEAD through
//! scoped reference names, never by parsing a per-worktree HEAD file.
use crate::{Context, ExitStatus, effects::refs, output_error, prune_packed::Stamp, stage::Snapshot};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_refs::{RefName, RefStore, Target};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{ErrorKind, Read},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

mod add;
mod expiry;
mod manage;
mod selection;

pub(crate) use manage::{check_gitlinks, writable};

// Hooks may stage files, but must leave a usable checkout index.
pub(crate) fn read_result_index<H: HashKind>(path: &Path) -> Result<Snapshot<H>> {
    let current = Stamp::get(path)?.ok_or_else(|| Error::invalid("missing worktree index after checkout"))?;
    let snapshot = Snapshot::<H>::read_for_lookup(path)
        .map_err(|e| Error::invalid(format!("invalid worktree index after checkout: {e}")))?;
    if snapshot.index.shared_base().is_some() {
        // Snapshot verifies the shared base, but expansion replaces the delta checksum.
        fori_index::Index::<H>::parse(snapshot.index.original_bytes().to_vec())?.verify_checksum()?;
    } else {
        snapshot.index.verify_checksum()?;
    }
    if !current.matches(path) || snapshot.metadata.as_ref().map(Stamp::from_metadata) != Some(current) {
        return Err(Error::invalid("worktree index changed during verification"));
    }
    Ok(snapshot)
}

pub(crate) fn check_result_index<H: HashKind>(path: &Path, verified: Option<Stamp>) -> Result<Option<Stamp>> {
    if verified.is_some_and(|stamp| stamp.matches(path)) {
        return Ok(verified);
    }
    let snapshot = read_result_index::<H>(path)?;
    // A delta stamp alone cannot vouch for the separate shared file.
    if snapshot.index.shared_base().is_some() {
        return Ok(None);
    }
    Ok(snapshot.metadata.as_ref().map(Stamp::from_metadata))
}

pub(crate) struct Registration {
    pub(crate) dir: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) head: Vec<u8>,
    main: bool,
    pub(crate) bare: bool,
}

impl Registration {
    pub(crate) fn is_main(&self) -> bool {
        self.main
    }

    /// The name HEAD leads to, or nothing if another writer removed this worktree since it was listed.
    pub(crate) fn head_branch<H: HashKind>(&self, store: &dyn RefStore<H>) -> Result<Option<Vec<u8>>> {
        match store.resolve(RefName::new(&self.head)?) {
            Ok(resolved) => Ok(Some(resolved.name)),
            Err(e) if e.is_not_found() && !self.main && !self.root.join(".git").exists() => Ok(None),
            Err(e) => Err(e),
        }
    }
}

pub(crate) fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Error::io("open worktree metadata", path, e)),
    };
    let mut bytes = Vec::new();
    file.take(1024 * 1024).read_to_end(&mut bytes).map_err(|e| Error::io("read worktree metadata", path, e))?;
    if bytes.len() >= 1024 * 1024 || bytes.contains(&0) {
        return Err(Error::corrupt("invalid worktree metadata"));
    }
    bytes.truncate(bytes.trim_ascii_end().len());
    Ok(Some(bytes))
}

// A registration outlives a missing worktree. Resolve the existing
// prefix, including any .. components in a relative backlink.
pub(crate) fn resolve_root(path: &Path) -> Result<PathBuf> {
    let (base, tail) = resolve_prefix(path)?;
    Ok(if tail.as_os_str().is_empty() { base } else { base.join(tail) })
}

fn resolve_prefix(path: &Path) -> Result<(PathBuf, &Path)> {
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(base) => {
                let tail = path.strip_prefix(ancestor).map_err(|_| Error::invalid("invalid worktree path"))?;
                return Ok((base, tail));
            }
            Err(e) if e.kind() == ErrorKind::NotFound && ancestor.file_name().is_some() => (),
            Err(e) => return Err(Error::io("resolve worktree path", ancestor, e)),
        }
    }
    Err(Error::invalid("invalid worktree path"))
}

fn per_tree_config(dir: &Path) -> Result<Option<(fori_repo::Config, Vec<u8>)>> {
    let file = dir.join("config.worktree");
    match file.symlink_metadata() {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(Error::io("inspect worktree config", &file, err)),
        Ok(meta) if !meta.is_file() => return Err(Error::unsupported("non-regular worktree config")),
        Ok(_) => (),
    }
    let bytes = fs::read(&file).map_err(|err| Error::io("read worktree config", &file, err))?;
    let mut config = fori_repo::Config::default();
    config.parse(fori_repo::Source { scope: fori_repo::Scope::Worktree, file: Some(file) }, &bytes)?;
    if config.entries().any(|(_, key, _)| key == b"include.path" || key.starts_with(b"includeif.")) {
        return Err(Error::unsupported("worktree config includes"));
    }
    Ok(Some((config, bytes)))
}

pub(crate) fn registrations(ctx: &Context<'_>) -> Result<Vec<Registration>> {
    enumerate(ctx, None, read)
}

fn enumerate(
    ctx: &Context<'_>,
    prune: Option<bool>,
    mut read_backlink: impl FnMut(&Path) -> Result<Option<Vec<u8>>>,
) -> Result<Vec<Registration>> {
    let pruning = prune.is_some();
    let layout = &ctx.repo.layout;
    let dir = layout.common_dir.clone();
    // A linked worktree sees the shared config, but not the main worktree's
    // private core.bare setting. Either can make the main HEAD unoccupied.
    let mut bare = ctx.repo.config.boolean("core.bare", layout.worktree.is_none())?;
    if !bare
        && layout.git_dir != dir
        && ctx.repo.config.boolean("extensions.worktreeconfig", false)?
        && let Some((config, _)) = per_tree_config(&dir)?
    {
        bare = config.boolean("core.bare", false)?;
    }
    let mut root = dir.clone();
    if root.file_name() == Some(OsStr::new(".git")) {
        root.pop();
    }
    let main_head = if layout.git_dir == dir { b"HEAD".to_vec() } else { b"main-worktree/HEAD".to_vec() };
    let directory = dir.join("worktrees");
    let mut out = vec![Registration { dir, root, head: main_head, main: true, bare }];
    if pruning {
        match directory.symlink_metadata() {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => return Err(Error::invalid("unsafe worktrees directory")),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(Error::io("inspect worktrees", &directory, e)),
        }
    }
    let entries = match fs::read_dir(&directory) {
        Ok(items) => items,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(Error::io("list worktrees", &directory, e)),
    };
    for item in entries {
        let item = item.map_err(|e| Error::io("list worktrees", &directory, e))?;
        let dir = item.path();
        let skip = |reason: &str| {
            if prune == Some(true) {
                eprintln!("Skipping worktrees/{}: {reason}", item.file_name().to_string_lossy());
            }
        };
        if !item.file_type().map_err(|e| Error::io("inspect worktree", &dir, e))?.is_dir() {
            skip("not a valid directory");
            continue;
        }
        let link = if pruning {
            // A stray directory or backlink alone is not proof of ownership.
            if ["locked", "HEAD.lock", "gitdir.lock", "modules"]
                .iter()
                .any(|name| !dir.join(name).symlink_metadata().is_err_and(|e| e.kind() == ErrorKind::NotFound))
            {
                continue;
            }
            let regular = crate::effects::registration::link_data;
            let link = match regular(&dir.join("gitdir")) {
                Ok(None) => {
                    skip("gitdir file does not exist");
                    continue;
                }
                Ok(Some(link)) if !link.is_empty() => link,
                Ok(Some(_)) => {
                    skip("invalid gitdir file");
                    continue;
                }
                Err(_) => {
                    skip("unable to read gitdir file");
                    continue;
                }
            };
            if regular(&dir.join("commondir"))?.as_deref() != Some(b"../..") {
                skip("unverified common directory");
                continue;
            }
            Some(link)
        } else {
            read_backlink(&dir.join("gitdir"))?
        };
        let Some(link) = link else { continue };
        if link.is_empty() {
            continue;
        }
        let mut root = PathBuf::from(OsStr::from_bytes(&link));
        if root.file_name() == Some(OsStr::new(".git")) {
            root.pop();
        } else if pruning {
            skip("invalid gitdir file");
            continue;
        }
        if root.is_relative() {
            root = resolve_root(&dir.join(root))?;
        }
        let head = [b"worktrees/".as_slice(), item.file_name().as_bytes(), b"/HEAD"].concat();
        out.push(Registration { dir, root, head, main: false, bare: false });
    }
    // List sorts by checkout path; prune reports missing registrations in directory order.
    if !pruning {
        out[1..].sort_unstable_by(|a, b| a.root.as_os_str().cmp(b.root.as_os_str()));
    }
    Ok(out)
}

pub(super) fn check_branch<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    branch: &[u8],
    include_current: bool,
) -> Result<()> {
    let skip = (!include_current).then_some(ctx.repo.layout.git_dir.as_path());
    check_branch_in(store, branch, &registrations(ctx)?, skip)
}

fn check_branch_in<H: HashKind>(
    store: &dyn RefStore<H>,
    branch: &[u8],
    trees: &[Registration],
    skip: Option<&Path>,
) -> Result<()> {
    for wt in trees {
        if wt.bare || skip == Some(wt.dir.as_path()) {
            continue;
        }
        let Some(head) = wt.head_branch(store)? else { continue };
        let mut occupied = head == branch;
        let short = branch.strip_prefix(b"refs/heads/").unwrap_or(branch);
        for file in ["rebase-merge/head-name", "rebase-apply/head-name", "BISECT_START"] {
            if file == "BISECT_START" && !wt.dir.join("BISECT_LOG").exists() {
                continue;
            }
            if read(&wt.dir.join(file))?.is_some_and(|name| name == branch || name == short) {
                occupied = true;
            }
        }
        if occupied {
            return Err(Error::invalid(format!(
                "'{}' is already used by worktree at '{}'",
                String::from_utf8_lossy(short),
                wt.root.display()
            )));
        }
    }
    Ok(())
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((cmd, args)) = args.split_first() else { return Ok(ExitStatus::Usage) };
    match cmd.as_bytes() {
        b"add" => match ctx.repo.layout.format {
            Format::Sha1 => add::run::<Sha1>(ctx, args),
            Format::Sha256 => add::run::<Sha256>(ctx, args),
        },
        cmd @ (b"lock" | b"unlock" | b"remove" | b"move" | b"repair") => match ctx.repo.layout.format {
            Format::Sha1 => manage::run::<Sha1>(ctx, cmd, args),
            Format::Sha256 => manage::run::<Sha256>(ctx, cmd, args),
        },
        b"list" | b"prune" => expiry::run(ctx, args, cmd == "prune"),
        b"--force" | b"-f" => Ok(ExitStatus::Usage),
        _ => Err(Error::unsupported("worktree subcommand")),
    }
}

// Listing keeps the registration visible even when HEAD has an invalid symref target.
fn listed_head<H: HashKind>(store: &dyn RefStore<H>, name: &[u8]) -> Result<(Id<H>, Option<Target<H>>)> {
    let head = RefName::new(name)?;
    match store.read(head) {
        Ok(target @ Some(Target::Symbolic(_))) => {
            let resolved = fori_refs::Resolved::follow(head, target, |name| store.read(name))?;
            Ok((resolved.id.unwrap_or_else(Id::null), Some(Target::Symbolic(resolved.name))))
        }
        Ok(Some(Target::Direct(id, peel))) => Ok((id, Some(Target::Direct(id, peel)))),
        Ok(None) => Ok((Id::null(), None)),
        Err(e) if matches!(e.reason(), fori_core::Reason::Corrupt(reason) if reason.starts_with("broken reference:")) => {
            Ok((Id::null(), None))
        }
        Err(e) => Err(e),
    }
}

fn display<H: HashKind>(ctx: &mut Context<'_>, verbose: bool, cutoff: u64) -> Result<ExitStatus> {
    let store = crate::revision::display_refs::<H>(&ctx.repo.layout)?;
    let objects = ctx.display_objects::<H>()?;
    let min = crate::revision::minimum(&ctx.repo.config, &objects)?;
    let quote = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut rows = Vec::new();
    let (mut width, mut abbrev) = (0, 0);
    for wt in registrations(ctx)? {
        let mut path = Vec::new();
        fori_diff::quote_path(&mut path, wt.root.as_os_str().as_bytes(), quote);
        let columns = crate::shortlog::columns(&path, true);
        width = width.max(columns);
        let mut label = Vec::new();
        let mut short = Vec::new();
        if wt.bare {
            label.extend_from_slice(b"(bare)");
        } else {
            let (id, raw) = listed_head(&*store, &wt.head)?;
            short.extend_from_slice(crate::revision::abbreviated(&objects, id, &id.hex(), min)?);
            abbrev = abbrev.max(short.len());
            match raw {
                Some(Target::Symbolic(name)) => {
                    label.push(b'[');
                    label.extend_from_slice(crate::update_ref::shorten(&*store, &name)?);
                    label.push(b']');
                }
                Some(Target::Direct(..)) => label.extend_from_slice(b"(detached HEAD)"),
                None => label.extend_from_slice(b"(error)"),
            }
        }
        if !wt.main {
            if let Some(reason) = read(&wt.dir.join("locked"))? {
                let reason = reason.trim_ascii();
                if verbose && !reason.is_empty() {
                    label.extend_from_slice(b"\n\tlocked: ");
                    label.extend_from_slice(reason);
                } else {
                    label.extend_from_slice(b" locked");
                }
            } else if wt.expired(cutoff)?.is_some() {
                label.extend_from_slice(if verbose {
                    b"\n\tprunable: gitdir file points to non-existent location"
                } else {
                    b" prunable"
                });
            }
        }
        rows.push((path, columns, short, label));
    }
    for (mut path, columns, short, label) in rows {
        let padded = path.len() + (width - columns) + 1;
        path.resize(padded, b' ');
        if !short.is_empty() {
            path.extend_from_slice(&short);
            path.resize(padded + abbrev + 1, b' ');
        }
        path.extend_from_slice(&label);
        ctx.line(&path)?;
    }
    Ok(ExitStatus::Success)
}

fn list<H: HashKind>(ctx: &mut Context<'_>, zero: bool, cutoff: u64) -> Result<ExitStatus> {
    let store = crate::revision::display_refs::<H>(&ctx.repo.layout)?;
    let mut out = Vec::new();
    let end = if zero { 0 } else { b'\n' };
    for wt in registrations(ctx)? {
        out.extend_from_slice(b"worktree ");
        out.extend_from_slice(wt.root.as_os_str().as_bytes());
        out.push(end);
        if wt.bare {
            out.extend_from_slice(b"bare");
            out.push(end);
        } else {
            let (id, raw) = listed_head(&*store, &wt.head)?;
            out.extend_from_slice(b"HEAD ");
            out.extend_from_slice(id.hex().as_bytes());
            out.push(end);
            match raw {
                Some(Target::Symbolic(name)) => {
                    out.extend_from_slice(b"branch ");
                    out.extend_from_slice(&name);
                    out.push(end);
                }
                Some(Target::Direct(..)) => {
                    out.extend_from_slice(b"detached");
                    out.push(end);
                }
                None => (),
            }
        }
        if !wt.main {
            if let Some(reason) = read(&wt.dir.join("locked"))? {
                let reason = reason.trim_ascii();
                out.extend_from_slice(b"locked");
                if !reason.is_empty() {
                    out.push(b' ');
                    if zero {
                        out.extend_from_slice(reason);
                    } else {
                        fori_diff::quote_path(&mut out, reason, ctx.repo.config.boolean("core.quotepath", true)?);
                    }
                }
                out.push(end);
            } else if wt.expired(cutoff)?.is_some() {
                out.extend_from_slice(b"prunable gitdir file points to non-existent location");
                out.push(end);
            }
        }
        out.push(end);
    }
    ctx.out.write_all(&out).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
