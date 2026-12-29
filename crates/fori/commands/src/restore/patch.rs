//! Apply selected hunks only to the image that was presented to the caller.
use super::{
    Action, Context, Decision, Disk, Error, HashKind, Item, LockedIndex, Mode, ObjectKind, PathState, RepoPath, Result,
    Trees, Updates, Worktree, hash_object, plan,
};
use super::{Format, Leaves, OsStrExt, OsString, Pathspec, Sha1, Sha256, Store, revision};
use crate::stage::Snapshot;
use crate::{
    ExitStatus,
    add::patch::pieces::{Pieces, Step},
    output_error, working,
};
use fori_core::Id;
use fori_diff::text::{Unified, Workspace, is_binary};
use fori_odb::ObjectStore;
use fori_work::FileStat;
use std::io::{self, Write};

struct Replacement<H: HashKind> {
    name: Vec<u8>,
    before: Option<(FileStat, Item<H>)>,
    mode: u32,
    data: Vec<u8>,
    saved: Option<Vec<u8>>,
}

/// An interactive editor may have run for minutes. Validate the entire
/// selection before removing anything, and never follow a replacement link.
fn install<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    snapshot: Snapshot<H>,
    choices: Vec<Replacement<H>>,
    work: Option<&Worktree>,
    staged: bool,
) -> Result<()> {
    if choices.is_empty() {
        return Ok(());
    }
    let lock = LockedIndex::reserve(ctx, &snapshot)?;
    let mut states = Vec::new();
    let mut bodies = Vec::new();
    let mut targets = Vec::new();
    for choice in &choices {
        let path = RepoPath::new(&choice.name)?;
        let target = if choice.mode == 0 {
            None
        } else {
            let id = if staged {
                objects.write(ObjectKind::Blob, &choice.data)?
            } else {
                hash_object::<H>(ObjectKind::Blob, &choice.data)?
            };
            Some(Item { id, mode: choice.mode })
        };
        targets.push((path, target));
        if let Some(work) = work {
            if work.stat(path)? != choice.before.map(|v| v.0) {
                return Err(Error::invalid("file changed during patch selection"));
            }
            let index = choice.before.map(|v| v.1);
            if target == index {
                return Err(Error::invalid("empty patch selection"));
            }
            let disk = if index.is_some() { Disk::Clean } else { Disk::Missing };
            states.push(PathState { path, trees: Trees::One, index, target, disk });
            if target.is_some() {
                bodies.push(choice.data.as_slice());
            }
        }
    }
    let mut stats = if let Some(work) = work {
        let Decision::Ready(plan) = plan(states, Mode::Discard)? else {
            return Err(Error::invalid("cannot apply selected hunks"));
        };
        let mut remaining = bodies.as_slice();
        work.execute_pages(&plan, |files, writer| {
            let (batch, rest) =
                remaining.split_at_checked(files.len()).ok_or_else(|| Error::invalid("patch body count"))?;
            remaining = rest;
            writer.write(batch)
        })?
    } else {
        Vec::new()
    }
    .into_iter();
    if staged {
        let mut updates = Updates::for_image(&snapshot);
        for (path, item) in targets {
            let action = match item {
                None => Action::Remove,
                Some(item) => {
                    Action::Stage(0, item.id, item.mode, stats.next().unwrap_or_default(), Default::default())
                }
            };
            updates.push(path.as_bytes(), action);
        }
        lock.bind(snapshot)?.check(ctx, updates)?.publish(ctx)?;
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Target {
    Reset,
    Checkout,
    Restore,
}

pub(crate) fn run(ctx: &mut Context<'_>, target: Target, args: &[OsString]) -> Result<ExitStatus> {
    let mut unified = crate::diff_tree::options::configured_patch(&ctx.repo.config)?;
    let mut args = args.iter();
    let mut settings = crate::add::patch::Settings::default();
    let mut positional = None;
    while let Some(arg) = args.next() {
        let word = arg.as_bytes();
        match word {
            b"--" => break,
            option if settings.option(option, &mut args)? => (),
            _ if word.starts_with(b"-") => return Err(Error::unsupported("interactive checkout option")),
            _ => {
                positional = Some(arg);
                break;
            }
        }
    }
    settings.apply(&mut unified);
    match ctx.repo.layout.format {
        Format::Sha1 => parse::<Sha1>(ctx, target, positional, args.as_slice(), unified),
        Format::Sha256 => parse::<Sha256>(ctx, target, positional, args.as_slice(), unified),
    }
}

fn parse<H: HashKind>(
    ctx: &mut Context<'_>,
    target: Target,
    positional: Option<&OsString>,
    paths: &[OsString],
    unified: Unified<'_>,
) -> Result<ExitStatus> {
    let mut paths = paths;
    let mut source = None;
    let mut by_path = Vec::new();
    let mut tree = None;
    if let Some(value) = positional {
        if target == Target::Reset {
            let explicit = paths.first().is_some_and(|s| s == "--");
            let name = value.as_bytes();
            let exists = !explicit && ctx.cwd.join(value).symlink_metadata().is_ok();
            if matches!(name, b"HEAD" | b"@") {
                if explicit {
                    paths = paths.get(1..).unwrap_or_default();
                }
            } else if let Ok(rev) = revision::resolve::<H>(ctx, name) {
                if exists {
                    return Err(Error::unsupported("ambiguous interactive path and revision"));
                }
                let objects = ctx.objects::<H>()?;
                tree = Some(
                    fori_history::peel(&objects, rev.id, fori_history::Peel::To(ObjectKind::Tree), &mut Vec::new())
                        .map_err(|_| Error::invalid(format!("Could not parse object '{}'.", value.to_string_lossy())))?
                        .0,
                );
                if explicit {
                    paths = paths.get(1..).unwrap_or_default();
                }
            } else if exists {
                by_path.push(value.clone());
                by_path.extend_from_slice(paths);
                paths = &by_path;
            } else if name.iter().all(u8::is_ascii_hexdigit) && !explicit {
                return Err(Error::invalid(format!(
                    "ambiguous argument '{}': unknown revision or path not in the working tree.\nUse '--' to separate paths from revisions, like this:\n'git <command> [<revision>...] -- [<file>...]'",
                    value.to_string_lossy()
                )));
            } else {
                return Err(Error::unsupported("interactive reset source or path"));
            }
        } else if target != Target::Restore && (value == "HEAD" || paths.first().is_some_and(|s| s == "--")) {
            source = Some(value.as_bytes());
            paths = paths.strip_prefix(&[OsString::from("--")]).unwrap_or(paths);
        } else {
            return Err(Error::unsupported("ambiguous interactive path"));
        }
    }
    if source.is_some_and(|s| s != b"HEAD") {
        return Err(Error::unsupported("interactive non-HEAD source"));
    }
    let spec = Pathspec::parse(&ctx.repo.layout.prefix, paths)?;
    if spec.needs_attributes() {
        return Err(Error::unsupported("interactive attribute pathspec"));
    }
    let destination = match (target, source) {
        (Target::Reset, _) if tree.is_some() => Destination::Apply,
        (Target::Reset, _) => Destination::Index,
        (Target::Checkout, Some(_)) => Destination::Both,
        _ => Destination::Work,
    };
    select::<H>(ctx, destination, spec, unified, tree)
}
#[derive(Clone, Copy, PartialEq)]
enum Destination {
    Index,
    Apply,
    Both,
    Work,
    Stash,
}
impl Destination {
    fn prompt(self, added: bool, deleted: bool) -> &'static str {
        match (self, added, deleted) {
            (Self::Stash, _, true) => "Stash deletion",
            (Self::Stash, _, _) => "Stash this hunk",
            (Self::Apply, true, _) => "Apply addition to index",
            (Self::Apply, _, true) => "Apply deletion to index",
            (Self::Apply, _, _) => "Apply this hunk to index",
            (Self::Index, true, _) => "Unstage addition",
            (Self::Index, _, true) => "Unstage deletion",
            (Self::Index, _, _) => "Unstage this hunk",
            (Self::Work, true, _) => "Discard addition from worktree",
            (Self::Work, _, true) => "Discard deletion from worktree",
            (Self::Work, _, _) => "Discard this hunk from worktree",
            (Self::Both, true, _) => "Discard addition from index and worktree",
            (Self::Both, _, true) => "Discard deletion from index and worktree",
            (Self::Both, _, _) => "Discard this hunk from index and worktree",
        }
    }
}

struct File<H: HashKind> {
    name: Vec<u8>,
    old: Option<Item<H>>,
    new: Option<Item<H>>,
    stat: Option<FileStat>,
    before: Vec<u8>,
    after: Vec<u8>,
}

fn select<H: HashKind>(
    ctx: &mut Context<'_>,
    destination: Destination,
    spec: Pathspec,
    unified: Unified<'_>,
    tree: Option<Id<H>>,
) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let work = if matches!(destination, Destination::Index | Destination::Apply) {
        None
    } else {
        Some(Worktree::open(ctx.root()?, &ctx.repo.config)?)
    };
    let files = collect(ctx, &objects, &snapshot, work.as_ref(), destination, spec, tree)?;
    if files.is_empty() {
        ctx.line(b"No changes.")?;
        return Ok(ExitStatus::Success);
    }
    let choices = interact(ctx, &objects, files, destination, unified).map_err(after_input)?;
    install(ctx, &objects, snapshot, choices, work.as_ref(), destination != Destination::Work).map_err(after_input)?;
    Ok(ExitStatus::Success)
}

fn after_input(err: Error) -> Error {
    if matches!(err.reason(), fori_core::Reason::Unsupported(_)) { Error::invalid(err.to_string()) } else { err }
}

pub(crate) fn stash<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    snapshot: Snapshot<H>,
    spec: Pathspec,
    unified: Unified<'_>,
    base: Id<H>,
    publish: impl FnOnce(&mut Context<'_>, Id<H>, Id<H>) -> Result<Option<Vec<OsString>>>,
) -> Result<ExitStatus> {
    let work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    // The selectable patch is HEAD -> disk, not index -> disk. Build the
    // saved work tree from HEAD even for staged paths outside the pathspec.
    let mut originals = std::collections::BTreeMap::new();
    fori_diff::staged(&Store(objects), Some(base), &snapshot.index, fori_diff::Intent::Show, |change| {
        let Some((before, after)) = change.before.zip(change.after) else {
            return Err(Error::unsupported("interactive stash staged addition or deletion"));
        };
        if before.mode != after.mode || !matches!(before.mode, 0o100644 | 0o100755) {
            return Err(Error::unsupported("interactive stash staged mode"));
        }
        originals.insert(change.path.to_vec(), before.id);
        Ok(())
    })?;
    let files = collect(ctx, objects, &snapshot, Some(&work), Destination::Stash, spec, Some(base))?;
    if files.is_empty() {
        ctx.line(b"No local changes to save")?;
        return Ok(ExitStatus::Success);
    }
    let choices = interact(ctx, objects, files, Destination::Stash, unified).map_err(after_input)?;
    if choices.is_empty() {
        eprintln!("No changes selected");
        return Ok(ExitStatus::Failure);
    }
    let reservation = LockedIndex::reserve(ctx, &snapshot).map_err(after_input)?;
    let mut edits = std::collections::BTreeMap::new();
    let mut cursor = snapshot.index.cursor();
    for (path, &id) in &originals {
        let entry = cursor.get(path, 0)?.ok_or_else(|| Error::invalid("missing staged stash path"))?;
        edits.insert(path.as_slice(), fori_index::Edit::Put(fori_index::Entry { id, ..entry }));
    }
    for choice in &choices {
        let path = choice.name.as_slice();
        let edit = if let Some(saved) = &choice.saved {
            let entry = cursor.get(path, 0)?.ok_or_else(|| Error::invalid("missing interactive stash entry"))?;
            let id = objects.write(ObjectKind::Blob, saved).map_err(after_input)?;
            fori_index::Edit::Put(fori_index::Entry { id, ..entry })
        } else {
            fori_index::Edit::Remove(path)
        };
        edits.insert(path, edit);
    }
    let full = snapshot.index.splice(&[], &Default::default()).map_err(after_input)?;
    let (index_tree, cache) = fori_diff::trees_for_splice(&Store(objects), &full).map_err(after_input)?;
    let edits = edits.into_values().collect::<Vec<_>>();
    let splice = snapshot.index.splice(&edits, &Default::default()).map_err(after_input)?;
    let (tree, _) = fori_diff::trees_for_splice(&Store(objects), &splice).map_err(after_input)?;
    if !snapshot.unchanged(&ctx.repo.layout.index_file) {
        return Err(Error::invalid("index changed during patch selection"));
    }
    // Hooks may read or update the real index. Recheck both the index and
    // the selected files after the stash receipt is safely published.
    let snapshot = if snapshot.index.extension(b"TREE") == Some(&cache) {
        drop(reservation);
        snapshot
    } else {
        let updates = Updates::for_image(&snapshot);
        let mut index = reservation.bind(snapshot)?.check(ctx, updates).map_err(after_input)?;
        index.prime(ctx, &cache).map_err(after_input)?;
        index.publish(ctx).map_err(after_input)?;
        let updated = Snapshot::<H>::read(&ctx.repo.layout.index_file).map_err(after_input)?;
        if fori_diff::trees_from_index(&Store(objects), &updated.index).map_err(after_input)? != index_tree {
            return Err(Error::invalid("index changed while refreshing stash"));
        }
        updated
    };
    let reset = publish(ctx, tree, index_tree).map_err(after_input)?;
    install(ctx, objects, snapshot, choices, Some(&work), false).map_err(after_input)?;
    if let Some(args) = reset {
        return crate::reset::run(ctx, &args).map_err(after_input);
    }
    Ok(ExitStatus::Success)
}

fn collect<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    snapshot: &Snapshot<H>,
    work: Option<&Worktree>,
    destination: Destination,
    spec: Pathspec,
    source: Option<Id<H>>,
) -> Result<Vec<File<H>>> {
    working::check_write_config(ctx)?;
    crate::merge::preflight::index(ctx, &snapshot.index)?;
    let tree = if matches!(destination, Destination::Stash | Destination::Apply) {
        source
    } else if destination == Destination::Work {
        None
    } else {
        revision::head::<H>(&ctx.repo.layout)?.id.map(|id| revision::tree(objects, id, &mut Vec::new())).transpose()?
    };
    let leaves = Leaves::read(&Store(objects), tree)?;
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &snapshot.index, |id, buf| objects.read(id, buf).map(|_| ()))?;
    working::preflight_racy(snapshot, &mut cleaner)?;
    let policy = working::policy(ctx)?;
    let mut cursor = snapshot.index.cursor();
    let mut current = cursor.advance()?;
    let mut pos = 0usize;
    let mut base = leaves.get(pos)?;
    let mut files = Vec::new();
    while let Some(name) = base.map(|i| i.0).into_iter().chain(current.map(|e| e.path)).min() {
        let e = current.filter(|v| v.path == name);
        let mut old = base.filter(|v| v.0 == name).map(|v| v.1);
        if old.is_some() {
            pos = pos.saturating_add(1);
            base = leaves.get(pos)?;
        }
        if e.is_some() {
            current = cursor.advance()?;
        }
        if e.is_some_and(|e| e.stage != 0) || !spec.matches(name, None)? {
            continue;
        }
        let index = e.map(|v| Item { mode: v.mode, id: v.id });
        if destination == Destination::Work {
            old = index;
        }
        let mut new = index;
        let mut after = Vec::new();
        let mut stat = None;
        if let Some(work) = &work {
            let path = RepoPath::new(name)?;
            stat = work.stat(path)?;
            if old == index
                && let (Some(entry), Some(file)) = (e, stat)
                && entry.stat.compare(entry.mode, &file.stat, file.mode, policy, false, false)
                    == fori_index::Comparison::Clean
                && !entry.stat.is_racy(entry.mode, snapshot.timestamp(), policy.nanoseconds)
            {
                continue;
            }
            if cleaner.would_convert(name)? {
                return Err(Error::unsupported("interactive converted path"));
            }
            if let Some(file) = stat {
                if index.is_none() || file.mode & 0o170000 != 0o100000 {
                    return Err(Error::unsupported("interactive converted or obstructed path"));
                }
                let mode = working::mode(&file, index.map(|v| v.mode), policy)?;
                cleaner.read(name, &file, &mut after)?;
                new = Some(Item { mode, id: hash_object::<H>(ObjectKind::Blob, &after)? });
            } else {
                new = None;
            }
            if destination == Destination::Both && new != index {
                return Err(Error::unsupported("interactive checkout with unstaged changes"));
            }
        }
        if old == new {
            continue;
        }
        if old.into_iter().chain(new).any(|v| !matches!(v.mode, 0o100644 | 0o100755))
            || old.zip(new).is_some_and(|(a, b)| a.mode != b.mode)
        {
            return Err(Error::unsupported("interactive mode change"));
        }
        let mut before = Vec::new();
        if let Some(old) = old {
            objects.read(&old.id, &mut before)?;
        }
        if work.is_none()
            && let Some(new) = new
        {
            objects.read(&new.id, &mut after)?;
        }
        if is_binary(&before) || is_binary(&after) || before == after {
            return Err(Error::unsupported("interactive binary or empty change"));
        }
        if destination == Destination::Apply {
            std::mem::swap(&mut old, &mut new);
            std::mem::swap(&mut before, &mut after);
        }
        files.push(File { name: name.to_vec(), old, new, stat, before, after });
    }
    Ok(files)
}

fn interact<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    files: Vec<File<H>>,
    destination: Destination,
    unified: Unified<'_>,
) -> Result<Vec<Replacement<H>>> {
    let minimum = revision::minimum(&ctx.repo.config, objects)?;
    let mut input = io::stdin().lock();
    let mut workspace = Workspace::default();
    let mut choices = Vec::new();
    for file in files {
        let mut patch = Vec::new();
        workspace.unified(&file.before, &file.after, unified, &mut patch)?;
        let path = &file.name;
        let old = file.old.map_or_else(Id::<H>::null, |v| v.id);
        let new = file.new.map_or_else(Id::<H>::null, |v| v.id);
        let (from, to) = if destination == Destination::Apply { (b"b/", b"a/") } else { (b"a/", b"b/") };
        let mut header = [b"diff --git ".as_slice(), from, path, b" ", to, path, b"\n"].concat();
        if let (None, Some(item)) = (file.old, file.new) {
            writeln!(header, "new file mode {:o}", item.mode).map_err(output_error)?;
        }
        if let (Some(item), None) = (file.old, file.new) {
            writeln!(header, "deleted file mode {:o}", item.mode).map_err(output_error)?;
        }
        header.extend_from_slice(b"index ");
        header.extend_from_slice(revision::abbreviated(objects, old, &old.hex(), minimum)?);
        header.extend_from_slice(b"..");
        header.extend_from_slice(revision::abbreviated(objects, new, &new.hex(), minimum)?);
        if let (Some(item), Some(_)) = (file.old, file.new) {
            write!(header, " {:o}", item.mode).map_err(output_error)?;
        }
        header.extend_from_slice(b"\n--- ");
        if file.old.is_some() {
            header.extend_from_slice(from);
            header.extend_from_slice(path);
        } else {
            header.extend_from_slice(b"/dev/null");
        }
        header.extend_from_slice(b"\n+++ ");
        if file.new.is_some() {
            header.extend_from_slice(to);
            header.extend_from_slice(path);
        } else {
            header.extend_from_slice(b"/dev/null");
        }
        header.push(b'\n');
        let mut pieces =
            Pieces::new(&patch, None, destination.prompt(file.old.is_none(), file.new.is_none()), file.new.is_some());
        ctx.out.write_all(&header).map_err(output_error)?;
        let quit = loop {
            match pieces.ask(ctx.out, &mut input)? {
                Step::Done => break false,
                Step::Quit => break true,
                Step::Edit(draft) => {
                    let edited = crate::config::editor::edit(ctx, "addp-hunk-edit.diff", &draft)?;
                    if !edited.is_empty() && !pieces.edited(&file.before, &edited)? {
                        eprintln!("error: patch does not apply");
                    }
                }
            }
        };
        ctx.line(b"")?;
        // Stash builds a forward patch for the saved tree, then reverses
        // that same patch. Checkout and reset select in reverse directly.
        let forward = destination == Destination::Apply;
        let hunks = if destination == Destination::Stash || forward {
            pieces.assemble()?
        } else {
            pieces.assemble_reverse()?
        };
        if !hunks.is_empty() {
            let image = if forward { &file.before } else { &file.after };
            let data = crate::apply::selected(image, &hunks, !forward, true)?
                .ok_or_else(|| Error::invalid("patch does not apply"))?;
            let target = if forward { file.new } else { file.old };
            let mode = if target.is_none() && data.is_empty() {
                0
            } else {
                file.old.or(file.new).ok_or_else(|| Error::invalid("missing patch mode"))?.mode
            };
            let saved = if destination == Destination::Stash && file.new.is_some() {
                Some(
                    crate::apply::selected(&file.before, &hunks, false, true)?
                        .ok_or_else(|| Error::invalid("stash patch does not apply"))?,
                )
            } else {
                None
            };
            choices.push(Replacement { name: file.name, before: file.stat.zip(file.new), mode, data, saved });
        }
        if quit {
            break;
        }
    }
    Ok(choices)
}
