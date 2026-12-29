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
    let mut paths = args.as_slice();
    let mut source = None;
    if let Some(value) = positional {
        if target != Target::Restore && (value == "HEAD" || paths.first().is_some_and(|s| s == "--")) {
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
        (Target::Reset, _) => Destination::Index,
        (Target::Checkout, Some(_)) => Destination::Both,
        _ => Destination::Work,
    };
    match ctx.repo.layout.format {
        Format::Sha1 => select::<Sha1>(ctx, destination, spec, unified),
        Format::Sha256 => select::<Sha256>(ctx, destination, spec, unified),
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Destination {
    Index,
    Both,
    Work,
    Stash,
}
impl Destination {
    fn prompt(self, added: bool, deleted: bool) -> &'static str {
        match (self, added, deleted) {
            (Self::Stash, _, true) => "Stash deletion",
            (Self::Stash, _, _) => "Stash this hunk",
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
) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let work =
        if destination != Destination::Index { Some(Worktree::open(ctx.root()?, &ctx.repo.config)?) } else { None };
    let files = collect(ctx, &objects, &snapshot, work.as_ref(), destination, spec)?;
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
    publish: impl FnOnce(&mut Context<'_>, Id<H>) -> Result<()>,
) -> Result<ExitStatus> {
    let work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let files = collect(ctx, objects, &snapshot, Some(&work), Destination::Stash, spec)?;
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
    let mut edits = Vec::new();
    let mut cursor = snapshot.index.cursor();
    for choice in &choices {
        let path = choice.name.as_slice();
        let edit = if let Some(saved) = &choice.saved {
            let entry = cursor.get(path, 0)?.ok_or_else(|| Error::invalid("missing interactive stash entry"))?;
            let id = objects.write(ObjectKind::Blob, saved).map_err(after_input)?;
            fori_index::Edit::Put(fori_index::Entry { id, ..entry })
        } else {
            fori_index::Edit::Remove(path)
        };
        edits.push(edit);
    }
    let splice = snapshot.index.splice(&edits, &Default::default())?;
    let (tree, _) = fori_diff::trees_for_splice(&Store(objects), &splice).map_err(after_input)?;
    if !snapshot.unchanged(&ctx.repo.layout.index_file) {
        return Err(Error::invalid("index changed during patch selection"));
    }
    // Hooks may read or update the real index. Recheck both the index and
    // the selected files after the stash receipt is safely published.
    drop(reservation);
    publish(ctx, tree).map_err(after_input)?;
    install(ctx, objects, snapshot, choices, Some(&work), false).map_err(after_input)?;
    Ok(ExitStatus::Success)
}

fn collect<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    snapshot: &Snapshot<H>,
    work: Option<&Worktree>,
    destination: Destination,
    spec: Pathspec,
) -> Result<Vec<File<H>>> {
    working::check_write_config(ctx)?;
    crate::merge::preflight::index(ctx, &snapshot.index)?;
    let tree = if matches!(destination, Destination::Work | Destination::Stash) {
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
        if matches!(destination, Destination::Work | Destination::Stash) {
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
        let mut header = [b"diff --git a/".as_slice(), path, b" b/", path, b"\n"].concat();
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
            header.extend_from_slice(b"a/");
            header.extend_from_slice(path);
        } else {
            header.extend_from_slice(b"/dev/null");
        }
        header.extend_from_slice(b"\n+++ ");
        if file.new.is_some() {
            header.extend_from_slice(b"b/");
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
        let hunks = if destination == Destination::Stash { pieces.assemble()? } else { pieces.assemble_reverse()? };
        if !hunks.is_empty() {
            let data = crate::apply::selected(&file.after, &hunks, true, true)?
                .ok_or_else(|| Error::invalid("patch does not apply"))?;
            let mode = if file.old.is_none() && data.is_empty() {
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
