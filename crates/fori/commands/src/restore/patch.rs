//! Apply selected hunks only to the image that was presented to the caller.
use super::{
    Action, Context, Decision, Disk, Error, HashKind, Item, LockedIndex, Mode, ObjectKind, PathState, RepoPath, Result,
    Trees, Updates, Worktree, hash_object, plan,
};
use super::{Format, Leaves, OsStrExt, OsString, Pathspec, Sha1, Sha256, Store, revision};
use crate::apply::{Rules, Whitespace, space::Style};
use crate::checkout_index::{self, Recipe};
use crate::stage::Snapshot;
use crate::{
    ExitStatus,
    add::patch::{Edit, paint::Paint, patch_labels, patch_name, pieces::Pieces, short_binary_error},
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
    recipe: Recipe,
    input_eol: &'static str,
    unconfigured_filter: bool,
    mode: u32,
    mode_patch: bool,
    data: Vec<u8>,
    saved: Option<Vec<u8>>,
    work_only: bool,
    allow_same: bool,
    index_mode: u32,
    index_data: Option<Vec<u8>>,
}

// A clean command would need to observe the installed file during Git's refresh.
fn optional_output_filter(config: &fori_repo::Conversion, name: &[u8]) -> bool {
    config.driver(name).is_some_and(|driver| {
        !driver.required && driver.process.is_none() && driver.clean.as_deref().is_none_or(<[u8]>::is_empty)
    })
}

fn verify_drivers<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    snapshot: &Snapshot<H>,
    choices: &[Replacement<H>],
) -> Result<()> {
    let mut names = choices.iter().filter_map(|choice| choice.recipe.1.as_deref()).peekable();
    let mut inactive = choices.iter().filter(|c| c.unconfigured_filter).peekable();
    if names.peek().is_none() && inactive.peek().is_none() && !choices.iter().any(|c| c.mode_patch) {
        return Ok(());
    }
    let fresh = crate::sparse_checkout::current_repo(ctx)?;
    let old = &ctx.repo.policies()?.conversion;
    let new = &fresh.policies()?.conversion;
    let changed = || Error::invalid("filter settings changed during patch selection");
    if old.auto != new.auto
        || old.input != new.input
        || old.crlf != new.crlf
        || ctx.repo.config.raw("core.attributesfile") != fresh.config.raw("core.attributesfile")
    {
        return Err(changed());
    }
    // A missing driver has no recipe. A peer may install one and change the attribute together.
    if inactive.peek().is_some() {
        let mut cleaner = fori_work::Cleaner::with_blobs(
            &fresh,
            &snapshot.index,
            checkout_index::blobs(objects, "expected attribute blob"),
        )?;
        for choice in inactive {
            let attrs = cleaner.checkout_attributes(&choice.name)?;
            if let fori_repo::Attribute::Value(name) = attrs.get(b"filter")
                && new.driver(name).is_some()
            {
                return Err(changed());
            }
        }
    }
    for name in names {
        let a = old.driver(name).ok_or_else(changed)?;
        let b = new.driver(name).ok_or_else(changed)?;
        if a.required != b.required || a.clean != b.clean || a.smudge != b.smudge || a.process != b.process {
            return Err(changed());
        }
    }
    Ok(())
}

/// An interactive editor may have run for minutes. Validate the entire
/// selection before removing anything, and never follow a replacement link.
fn install<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    snapshot: Snapshot<H>,
    choices: Vec<Replacement<H>>,
    mut work: Option<Worktree>,
    destination: Destination,
) -> Result<()> {
    if choices.is_empty() {
        return Ok(());
    }
    let staged = !matches!(destination, Destination::Work | Destination::ApplyWork | Destination::Stash);
    let lock = LockedIndex::reserve(ctx, &snapshot)?;
    verify_drivers(ctx, objects, &snapshot, &choices)?;
    let mut states = Vec::new();
    let mut bodies = Vec::new();
    let mut updates = Updates::for_image(&snapshot);
    let mut cursor = snapshot.index.cursor();
    let mut stat_only = true;
    let mut refresh = Vec::new();
    // Git refreshes a clean preimage before prompting. A matching converted output can supersede it.
    let preimage_stat = |choice: &Replacement<H>, entry: fori_index::Entry<'_, H>| {
        let (file, prior) = choice.before?;
        (!staged
            && !entry.flags.intent_to_add
            && entry.id == prior.id
            && entry.mode == prior.mode
            && entry.stat != file.stat)
            .then_some(file.stat)
    };
    let mut observed = Vec::new();
    let mut missing = Vec::new();
    let local_rules = || {
        fori_work::Cleaner::with_blobs(
            &ctx.repo,
            &snapshot.index,
            checkout_index::blobs(objects, "expected attribute blob"),
        )
    };
    let mut rules = (!staged && destination != Destination::Stash && choices.iter().any(|c| c.recipe == (None, None)))
        .then(local_rules)
        .transpose()?;
    for choice in &choices {
        let path = RepoPath::new(&choice.name)?;
        let target = if choice.mode == 0 {
            None
        } else {
            let id = hash_object::<H>(ObjectKind::Blob, &choice.data)?;
            Some(Item { id, mode: choice.mode })
        };
        let mut restored = false;
        if staged && !choice.work_only {
            let action = if let Some(item) = target {
                let id = match &choice.index_data {
                    Some(bytes) => hash_object::<H>(ObjectKind::Blob, bytes)?,
                    None => item.id,
                };
                let entry = cursor.get(path.as_bytes(), 0)?;
                let same = entry.filter(|e| e.id == id && e.mode == choice.index_mode && !e.flags.intent_to_add);
                if same.is_some() && work.is_none() && choice.allow_same {
                    continue;
                }
                stat_only &= same.is_some();
                Action::Stage(0, id, choice.index_mode, Default::default(), same.map(|e| e.flags).unwrap_or_default())
            } else {
                stat_only = false;
                Action::Remove
            };
            updates.push(path.as_bytes(), action);
        } else if let Some(rules) = &mut rules
            && choice.recipe == (None, None)
            && let Some(item) = target
            && let Some(entry) = cursor.get(path.as_bytes(), 0)?
            && !entry.flags.skip_worktree
            && !entry.flags.intent_to_add
            && (entry.id, entry.mode) == (item.id, item.mode)
        {
            // Refresh fully restored files, not rejected hunks. Indexed rules
            // may become visible once we create a previously missing parent.
            use fori_repo::Attribute;
            let attrs = rules.indexed_attributes(path.as_bytes())?;
            let conversion = &ctx.repo.policies()?.conversion;
            let plain = !choice.data.contains(&b'\r') || {
                !conversion.auto
                    && !conversion.input
                    && attrs.get(b"text") == Attribute::Unspecified
                    && attrs.get(b"crlf") == Attribute::Unspecified
                    && attrs.get(b"eol") == Attribute::Unspecified
            };
            if plain
                && !matches!(attrs.get(b"filter"), Attribute::Value(name) if conversion.driver(name).is_some())
                && attrs.get(b"ident") != Attribute::Set
                && attrs.get(b"working-tree-encoding") == Attribute::Unspecified
            {
                updates.push(path.as_bytes(), Action::Stage(0, item.id, item.mode, Default::default(), entry.flags));
                restored = true;
            }
        } else if !staged
            && choice.recipe != (None, None)
            && let Some(entry) = cursor.get(path.as_bytes(), 0)?
            && let Some(stat) = preimage_stat(choice, entry)
        {
            updates.push(path.as_bytes(), Action::Stage(0, entry.id, entry.mode, stat, entry.flags));
        }
        if let Some(work) = &work {
            if work.stat(path)? != choice.before.map(|v| v.0) {
                return Err(Error::invalid("file changed during patch selection"));
            }
            if let Some((file, _)) = choice.before {
                observed.push((path, file));
            } else {
                missing.push(path);
            }
            let index = choice.before.map(|v| v.1);
            // An edit or whitespace fix can reproduce the preimage. Still replace the observed file.
            let disk = match index {
                Some(_) if target != index => Disk::Clean,
                Some(_) if choice.allow_same => Disk::Modified,
                None if target.is_some() => Disk::Missing,
                _ => return Err(Error::invalid("empty patch selection")),
            };
            states.push(PathState { path, trees: Trees::One, index, target, disk });
            if target.is_some() {
                bodies.push(choice.data.as_slice());
                // A one-shot driver need not round-trip to the staged blob.
                refresh.push(
                    restored
                        || staged
                            && !choice.work_only
                            && choice.index_mode == choice.mode
                            && choice.index_data.is_none()
                            && choice.recipe.1.is_none()
                            && !((choice.mode_patch || choice.unconfigured_filter) && choice.recipe.0.is_some()),
                );
            }
        }
    }
    let Decision::Ready(mut plan) = plan(states, Mode::Discard)? else {
        return Err(Error::invalid("cannot apply selected hunks"));
    };
    plan.expect_removals(observed)?;
    // Hunks, object IDs and staged data use canonical bytes. Only the worktree
    // copy is converted, after confirming the rules shown during selection.
    let converted;
    if work.is_some() && destination != Destination::Stash && !plan.files.is_empty() {
        let prepared = checkout_index::prepare_resolved(ctx, objects, &snapshot, None, &plan, true)?;
        let selected = choices.iter().filter(|c| c.mode != 0).map(|c| &c.recipe);
        if !prepared.recipes().iter().eq(selected.clone()) {
            return Err(Error::invalid("attributes changed during patch selection"));
        }
        if prepared.recipes().iter().any(|r| *r != (None, None)) {
            let mut input = bodies.iter();
            converted = prepared.preconvert(ctx, &snapshot, &plan, |_, out| {
                out.extend_from_slice(input.next().ok_or_else(|| Error::invalid("patch body count"))?);
                Ok(())
            })?;
            if prepared.has_filters() {
                verify_drivers(ctx, objects, &snapshot, &choices)?;
                let current = checkout_index::prepare_resolved(ctx, objects, &snapshot, None, &plan, true)?;
                if !current.recipes().iter().eq(selected) {
                    return Err(Error::invalid("attributes changed during patch conversion"));
                }
            }
            let needs_proof = |c: &Replacement<H>| {
                c.recipe != (None, None)
                    && (c.before.is_none() || c.mode_patch || c.unconfigured_filter || c.recipe.1.is_some())
            };
            if choices.iter().any(needs_proof) {
                let config = &ctx.repo.policies()?.conversion;
                let mut cleaner = local_rules()?;
                let mut index = snapshot.index.cursor();
                let outputs = choices.iter().filter(|c| c.mode != 0);
                for ((choice, bytes), same) in outputs.zip(&converted).zip(&mut refresh) {
                    if *same
                        || !needs_proof(choice)
                        || choice.recipe.1.as_deref().is_some_and(|name| !optional_output_filter(config, name))
                    {
                        continue;
                    }
                    // The actual output must clean back to the staged bytes and mode.
                    // Require a loaded parent so the proof cannot discover a new filter on a second lookup.
                    if let Some(end) = choice.name.iter().rposition(|&b| b == b'/')
                        && cleaner.stat_cached(&choice.name[..end])?.is_none()
                    {
                        continue;
                    }
                    let attrs = cleaner.attributes(&choice.name, false)?;
                    if checkout_index::recipe(&attrs, config)? != choice.recipe {
                        return Err(Error::invalid("attributes changed before patch refresh"));
                    }
                    let mut canonical = bytes.to_vec();
                    cleaner.convert_input(&choice.name, &mut canonical)?;
                    if staged && !choice.work_only {
                        *same = choice.index_mode == choice.mode
                            && canonical == choice.index_data.as_ref().unwrap_or(&choice.data).as_slice();
                    } else if let Some(entry) = index.get(&choice.name, 0)?
                        && !entry.flags.intent_to_add
                        && !entry.flags.skip_worktree
                        && entry.mode == choice.mode
                        && hash_object::<H>(ObjectKind::Blob, &canonical)? == entry.id
                    {
                        if preimage_stat(choice, entry).is_none() {
                            updates.push(
                                &choice.name,
                                Action::Stage(0, entry.id, entry.mode, Default::default(), entry.flags),
                            );
                        }
                        *same = true;
                    }
                }
            }
            bodies = converted.iter().map(AsRef::as_ref).collect();
        }
    }
    // A mode-only decision still rewrites bytes. Check clean rules after prompts and sibling filters.
    if work.is_some() && destination != Destination::Stash && choices.iter().any(|c| c.mode == 0 || c.mode_patch) {
        let mut cleaner = local_rules()?;
        let config = &ctx.repo.policies()?.conversion;
        let mut stats = refresh.iter_mut();
        for choice in &choices {
            let same = if choice.mode != 0 { stats.next() } else { None };
            if choice.mode != 0 && !choice.mode_patch {
                continue;
            }
            // Pin the existing parent before convert_input can look up a driver again.
            let attrs = if choice.mode_patch {
                cleaner.attributes(&choice.name, false)?
            } else {
                cleaner.checkout_attributes(&choice.name)?
            };
            // A clean-only rule such as text eol=lf need not change the checkout recipe.
            if fori_work::eol_attr(&attrs) != choice.input_eol
                || checkout_index::recipe(&attrs, config)? != choice.recipe
            {
                return Err(Error::invalid(if choice.mode == 0 {
                    "attributes changed before patch removal"
                } else {
                    "attributes changed before patch mode change"
                }));
            }
            // A blob committed before text normalization may contain literal CRLF.
            if let Some(same) = same
                && *same
                && choice.recipe == (None, None)
                && choice.data.contains(&b'\r')
            {
                let mut canonical = choice.data.clone();
                cleaner.convert_input(&choice.name, &mut canonical)?;
                *same = canonical == choice.data;
            }
        }
    }
    let publish = !updates.is_empty();
    let original =
        (destination != Destination::Stash && work.is_some()).then(|| checkout_index::index_identity(&snapshot));
    let mut written = None;
    let apply = || {
        if publish && !stat_only {
            let mut transaction = objects.transaction();
            for choice in &choices {
                if choice.mode != 0 && !choice.work_only {
                    transaction.write(ObjectKind::Blob, choice.index_data.as_ref().unwrap_or(&choice.data))?;
                }
            }
            transaction.commit()?;
        }
        let Some(work) = &mut work else { return Ok(Vec::new()) };
        if !plan.removals.is_empty() {
            work.verify_absent(&missing)?;
        }
        if destination != Destination::Stash && !plan.removals.is_empty() {
            if !plan.edits.iter().map(|(name, _)| name.as_bytes()).eq(choices.iter().map(|c| c.name.as_slice())) {
                return Err(Error::invalid("patch removal order changed"));
            }
            super::save_inputs(ctx, work, &plan)?;
        }
        let stats = checkout_index::write_bodies(work, &plan, &bodies).inspect_err(|_| work.restore_unopened())?;
        let stats = written.insert(stats);
        // A hunk applied to a different index image cannot borrow the worktree stat.
        Ok(plan
            .files
            .iter()
            .zip(stats.iter().copied())
            .zip(refresh)
            .filter(|(_, same)| publish && *same)
            .map(|(((path, _), stat), _)| (path.as_bytes().to_vec(), stat))
            .collect())
    };
    let result = if publish {
        let checked = lock.bind(snapshot)?.check(ctx, updates)?;
        if stat_only { checked.publish_sparse(ctx, None, apply) } else { checked.publish_paths(ctx, apply) }
    } else if destination == Destination::Stash {
        apply().map(drop)
    } else {
        apply().and_then(|_| lock.release_submodule())
    };
    let Some(mut work) = work else { return result };
    if result.is_err()
        && let Some(stats) = written
    {
        // A hook may have failed after installing the index. Reacquire the
        // reservation and prove the original image before undoing any path.
        if let Ok(current) = LockedIndex::<H>::take(ctx)
            && Some(checkout_index::index_identity(current.base())) == original
        {
            for (((path, _), stat), data) in plan.files.iter().zip(stats).zip(&bodies) {
                checkout_index::discard_filtered(&work, path.as_bytes(), stat, data);
            }
            work.restore_unopened();
        } else {
            eprintln!("error: cannot verify the original index; inspect the worktree before retrying");
        }
    }
    if let Err(error) = work.release_inputs(result.is_ok()) {
        if result.is_ok() {
            if publish {
                eprintln!("warning: patch index was installed; inspect the worktree before retrying");
            }
            return Err(error);
        }
        eprintln!("error: {error}");
    }
    result
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Target {
    Reset,
    Checkout,
    Restore,
    RestoreIndex,
    RestoreBoth,
}

// Find the real separator as well as the request: a detached filename can
// itself be `-p` or `--`, even when a later option clears that filename.
pub(crate) fn requested(target: Target, args: &[OsString]) -> Option<usize> {
    let mut words = args.iter().enumerate();
    let mut patch = false;
    while let Some((i, arg)) = words.next() {
        match arg.as_bytes() {
            b"--" => return patch.then_some(i),
            b"--patch" => patch = true,
            [b'-', b'-', name @ ..]
                if target == Target::Restore && super::SOURCE.starts_with(name) && !super::STAGED.starts_with(name) =>
            {
                words.next();
            }
            flag if target != Target::Reset && super::conflict::takes_style(flag) => {
                words.next();
            }
            b"--unified" | b"--inter-hunk-context" => {
                words.next();
            }
            name if crate::reset::takes_path_filename(name) => {
                words.next();
            }
            [b'-', short @ ..] => {
                for (j, &c) in short.iter().enumerate() {
                    match c {
                        b'p' => patch = true,
                        b'q' | b'N' if target == Target::Reset => (),
                        b'q' | b'2' | b'3' | b'm' if target != Target::Reset => (),
                        b'S' | b'W' if target == Target::Restore => (),
                        b'f' | b'd' if target == Target::Checkout => (),
                        _ => {
                            if j + 1 == short.len() && (c == b'U' || (c == b's' && target == Target::Restore)) {
                                words.next();
                            }
                            break;
                        }
                    }
                }
            }
            _ => (),
        }
    }
    patch.then_some(args.len())
}

pub(crate) fn run(ctx: &mut Context<'_>, target: Target, args: &[OsString], end: usize) -> Result<ExitStatus> {
    use crate::options::{Argument, Flags};

    let mut unified = crate::add::patch::configured(ctx)?;
    let mut input = crate::reset::PathInput::default();
    let mut overlay = false;
    let mut manual = false;
    let mut selection = super::Selection::default();
    let mut operands = Vec::new();
    fori_core::trace::mode(if target == Target::Reset { "patch-interactive" } else { "patch" });
    let mut context = -1;
    let mut inter_hunk = -1;
    // Only the separator ends option parsing. A late option must never select a same-named file.
    let (before, literal) = args.split_at(end);
    let mut flags = Flags::with_dash_operand(before);
    let mut patch = false;
    while let Some(arg) = flags.next() {
        let flag = match arg {
            Argument::Flag(flag) => flag,
            Argument::Operand(path) => {
                operands.push(path.clone());
                continue;
            }
        };
        match flag {
            b"p" | b"--patch" => patch = true,
            raw if let Some(name) = crate::reset::path_input(raw) => {
                if let Some(status) = input.option(ctx, name, || flags.value())? {
                    return Ok(status);
                }
            }
            flag if target != Target::Restore
                && let Some(advance) = crate::reset::auto_advance(flag) =>
            {
                manual = !advance
            }
            flag if target == Target::Reset && crate::reset::patch_option(flag)? => (),
            b"q" | b"--quiet" | b"--no-quiet" if target == Target::Checkout => (),
            flag if target != Target::Reset && selection.conflicts.simple(flag, target == Target::Checkout) => (),
            flag if target != Target::Reset && super::conflict::path_option(flag) => {
                use super::conflict::Command;
                let command = if target == Target::Checkout { Command::Checkout } else { Command::Restore };
                if !selection.conflicts.long(flag, command, || flags.value())? {
                    return Ok(ExitStatus::Usage);
                }
            }
            flag if target != Target::Reset
                && let Some(value) = super::overlay_option(flag) =>
            {
                overlay = value
            }
            raw if target == Target::Restore
                && let Some(flag) = super::selection_option(raw) =>
            {
                if let Some(status) = selection.option(flag, || flags.value())? {
                    return Ok(status);
                }
            }
            _ => {
                let mut parts = flag.splitn(2, |&b| b == b'=');
                let slot = match parts.next() {
                    Some(b"U" | b"--unified") => &mut context,
                    Some(b"--inter-hunk-context") => &mut inter_hunk,
                    _ => {
                        eprintln!("error: unknown interactive checkout option '{}'", String::from_utf8_lossy(flag));
                        return Ok(ExitStatus::Usage);
                    }
                };
                let Some(value) = parts.next().or_else(|| flags.value()) else {
                    eprintln!("error: option '{}' requires a value", String::from_utf8_lossy(flag));
                    return Ok(ExitStatus::Usage);
                };
                let Some(n) = std::str::from_utf8(value).ok().and_then(|v| v.parse::<i32>().ok()) else {
                    eprintln!("error: option '{}' expects a number", String::from_utf8_lossy(flag));
                    return Ok(ExitStatus::Usage);
                };
                *slot = n;
            }
        }
    }
    if !patch {
        return Err(Error::unsupported("missing interactive checkout option"));
    }
    // A final -1 restores the configured value, even after a prior override.
    for (value, slot, flag) in
        [(context, &mut unified.context, "--unified"), (inter_hunk, &mut unified.inter_hunk, "--inter-hunk-context")]
    {
        if value < -1 {
            return Err(Error::invalid(format!("'{flag}' cannot be negative")));
        }
        if let Ok(n) = usize::try_from(value) {
            *slot = n;
        }
    }
    if target == Target::Checkout && !literal.is_empty() && operands.len() > 1 {
        return Err(Error::invalid(format!("only one reference expected, {} given.", operands.len())));
    }
    // Checkout and reset need the separator for revision disambiguation.
    operands.extend_from_slice(if target == Target::Restore { literal.get(1..).unwrap_or_default() } else { literal });
    if overlay {
        return Err(Error::invalid("options '-p' and '--overlay' cannot be used together"));
    }
    let target = match selection.destinations()? {
        (true, true) => Target::RestoreBoth,
        (true, false) => Target::RestoreIndex,
        _ => target,
    };
    match ctx.repo.layout.format {
        Format::Sha1 => parse::<Sha1>(ctx, target, input, &operands, unified, selection, manual),
        Format::Sha256 => parse::<Sha256>(ctx, target, input, &operands, unified, selection, manual),
    }
}

fn parse<'a, H: HashKind>(
    ctx: &mut Context<'_>,
    target: Target,
    input: crate::reset::PathInput<'_>,
    paths: &'a [OsString],
    unified: Unified<'_>,
    selection: super::Selection<'a>,
    manual: bool,
) -> Result<ExitStatus> {
    let mut source = selection.source;
    let mut kind = if target == Target::Checkout { super::Source::Checkout } else { super::Source::Restore };
    let mut paths = paths;
    let mut tree = None;
    if target == Target::Reset {
        let (name, selected) = crate::reset::operands::<H>(ctx, paths)?;
        paths = selected;
        if !matches!(name, b"HEAD" | b"@") {
            let rev = revision::resolve::<H>(ctx, name)?;
            let objects = ctx.objects::<H>()?;
            tree = Some(
                fori_history::peel(&objects, rev.id, fori_history::Peel::To(ObjectKind::Tree), &mut Vec::new())
                    .map_err(|_| {
                        Error::invalid(format!("Could not parse object '{}'.", String::from_utf8_lossy(name)))
                    })?
                    .0,
            );
        }
    } else if target == Target::Checkout && paths.first().is_some_and(|arg| arg == "--") {
        paths = &paths[1..];
    } else if target == Target::Checkout
        && let Some((value, rest)) = paths.split_first()
    {
        // Before `--`, checkout tries the previous branch before falling back to a literal dash.
        let name = crate::switch::checkout_name(value.as_bytes());
        let explicit = rest.first().is_some_and(|s| s == "--");
        if explicit || name.windows(3).any(|w| w == b"...") || crate::switch::checkout_revision::<H>(ctx, name).is_ok()
        {
            if !explicit {
                crate::switch::verify_non_filename(ctx, name)?;
                if input.specified {
                    kind = super::Source::BeforeList { detach: selection.conflicts.detach };
                }
            }
            source = Some(name);
            paths = if explicit { &rest[1..] } else { rest };
        }
    }
    if let Some(name) = source {
        tree = Some(crate::switch::source_tree(ctx, &ctx.objects::<H>()?, name, kind)?);
    }
    if selection.conflicts.detach
        && let Some(path) = paths.first()
    {
        return Err(crate::switch::detach_path(path.as_bytes()));
    }
    input.check_patch(ctx, paths, target == Target::Reset, selection.conflicts.detach)?;
    if selection.conflicts.ignore_skip && ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::unsupported("interactive sparse checkout ignoring skip bits"));
    }
    // A side flag is accepted for worktree patches, but does not change the patch input.
    selection.conflicts.check(matches!(target, Target::RestoreBoth | Target::RestoreIndex), source.is_some(), true)?;
    let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, paths)?;
    if spec.needs_attributes() {
        return Err(Error::unsupported("interactive attribute pathspec"));
    }
    let destination = match (target, source) {
        (Target::Reset, _) if tree.is_some() => Destination::Apply,
        (Target::Reset, _) => Destination::Index,
        (Target::RestoreIndex, None | Some(b"HEAD")) => Destination::Index,
        (Target::RestoreIndex, _) => Destination::Apply,
        (Target::RestoreBoth, None | Some(b"HEAD")) => Destination::Both,
        (Target::RestoreBoth, _) => Destination::ApplyBoth,
        (Target::Checkout, Some(b"HEAD" | b"@")) => Destination::Both,
        (Target::Checkout, Some(_)) => Destination::ApplyBoth,
        (Target::Restore, Some(name)) if !matches!(name, b"HEAD" | b"@") => Destination::ApplyWork,
        _ => Destination::Work,
    };
    select::<H>(ctx, destination, spec, unified, tree, manual)
}
#[derive(Clone, Copy, PartialEq)]
enum Destination {
    Index,
    Apply,
    ApplyWork,
    ApplyBoth,
    Both,
    Work,
    Stash,
}
impl Destination {
    fn forward(self) -> bool {
        matches!(self, Self::Apply | Self::ApplyWork | Self::ApplyBoth)
    }
    fn mode_prompt(self) -> &'static str {
        match self {
            Self::Index => "Unstage mode change",
            Self::Apply => "Apply mode change to index",
            Self::Work => "Discard mode change from worktree",
            Self::ApplyWork => "Apply mode change to worktree",
            Self::Both => "Discard mode change from index and worktree",
            Self::ApplyBoth => "Apply mode change to index and worktree",
            Self::Stash => "Stash mode change",
        }
    }
    fn prompt(self, added: bool, deleted: bool) -> &'static str {
        match (self, added, deleted) {
            (Self::Stash, _, true) => "Stash deletion",
            (Self::Stash, _, _) => "Stash this hunk",
            (Self::Apply, true, _) => "Apply addition to index",
            (Self::Apply, _, true) => "Apply deletion to index",
            (Self::Apply, _, _) => "Apply this hunk to index",
            (Self::ApplyBoth, true, _) => "Apply addition to index and worktree",
            (Self::ApplyBoth, _, true) => "Apply deletion to index and worktree",
            (Self::ApplyBoth, _, _) => "Apply this hunk to index and worktree",
            (Self::ApplyWork, true, _) => "Apply addition to worktree",
            (Self::ApplyWork, _, true) => "Apply deletion to worktree",
            (Self::ApplyWork, _, _) => "Apply this hunk to worktree",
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

enum IndexCheck {
    NotNeeded,
    Different { bytes: Vec<u8>, mode: u32 },
    Exists { refresh: bool },
    Unmerged,
}

struct File<H: HashKind> {
    name: Vec<u8>,
    old: Option<Item<H>>,
    new: Option<Item<H>>,
    stat: Option<FileStat>,
    recipe: Recipe,
    input_eol: &'static str,
    unconfigured_filter: bool,
    index: IndexCheck,
    binary: bool,
    whitespace: Option<Style>,
    before: Vec<u8>,
    after: Vec<u8>,
}

fn select<H: HashKind>(
    ctx: &mut Context<'_>,
    destination: Destination,
    spec: Pathspec,
    unified: Unified<'_>,
    tree: Option<Id<H>>,
    manual: bool,
) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let work = if matches!(destination, Destination::Index | Destination::Apply) {
        None
    } else {
        Some(Worktree::open(ctx.root()?, &ctx.repo.config)?)
    };
    let tree = if tree.is_some() || matches!(destination, Destination::Work | Destination::Apply) {
        tree
    } else {
        revision::head::<H>(&ctx.repo.layout)?.id.map(|id| revision::tree(&objects, id, &mut Vec::new())).transpose()?
    };
    let mut expand = false;
    let rules = snapshot.sparse_rules(ctx, true)?;
    if let Some(rules) = &rules
        && matches!(destination, Destination::Index | Destination::ApplyBoth | Destination::Both)
    {
        crate::merge::preflight::index(ctx, &snapshot.index)?;
        fori_diff::staged(&Store(&objects), tree, &snapshot.index, fori_diff::Intent::Show, |change| {
            if !rules.includes(change.path) {
                if !matches!((change.before, change.after), (Some(a),Some(b)) if a.mode == b.mode && a.mode & 0o170000 == 0o100000)
                {
                    return Err(Error::unsupported("interactive structural sparse patch"));
                }
                expand = true;
            }
            Ok(())
        })?;
    } else {
        crate::merge::preflight::patch_index(ctx, &snapshot.index)?;
    }
    let snapshot = if expand { crate::sparse_checkout::expand_snapshot(ctx, snapshot)?.0 } else { snapshot };
    let refresh = (snapshot.index.conflicts().len() != 0).then_some(&snapshot.index);
    let (files, _) = collect(ctx, &objects, &snapshot, work.as_ref(), destination, spec, tree)?;
    if expand
        && let Some(rules) = &rules
        && files.iter().filter_map(Slot::selectable).any(|file| rules.includes(&file.name))
    {
        return Err(Error::unsupported("mixed interactive sparse patch"));
    }
    if expand
        && work.is_some()
        && (files.len() > 1 || files.iter().filter_map(Slot::selectable).any(|file| file.stat.is_some()))
    {
        return Err(Error::unsupported("multiple or populated excluded worktree patches"));
    }
    let advise = expand && crate::sparse_checkout::advise_expansion(ctx)?;
    // Index-only modes skip the initial refresh, but still refresh after each application.
    if work.is_some()
        && let Some(index) = refresh
    {
        crate::stage::needs_merge(ctx.out, index)?;
    }
    let paint = Paint::new(ctx)?;
    if files.is_empty() {
        paint.error(ctx.out, &[b"No changes."])?;
        return Ok(ExitStatus::Success);
    }
    let unmerged = files.iter().any(|slot| matches!(slot, Slot::Unmerged(_)));
    let skipped = !files.iter().any(|slot| slot.selectable().is_some());
    if skipped && (!paint.has_filter() || unmerged && work.is_some()) {
        if !unmerged {
            paint.error(ctx.out, &[b"Only binary files changed."])?;
        }
        return Ok(ExitStatus::Success);
    }
    if paint.has_filter() {
        // add-patch consults color.diff and color.ui, not the legacy diff.color alias.
        if ctx.repo.config.raw("color.diff").is_none() && ctx.repo.config.raw("diff.color").is_some() {
            return Err(Error::unsupported("interactive diff filter with legacy diff color"));
        }
        if unmerged && work.is_some() {
            return Err(Error::unsupported("interactive diff filter with combined conflict diff"));
        }
    }
    let Some(choices) =
        interact(ctx, &objects, (files, refresh), destination, unified, manual, paint).map_err(after_input)?
    else {
        return Ok(ExitStatus::Failure);
    };
    if expand
        && !choices.is_empty()
        && let Some(rules) = &rules
    {
        if advise {
            crate::sparse_checkout::expansion_advice(ctx);
        }
        let mut trees = crate::apply::SparseTrees::new(&objects);
        let mut updates = Updates::for_image(&snapshot);
        for choice in choices {
            if choice.mode == 0 || choice.work_only || work.is_some() {
                return Err(Error::invalid("unexpected sparse patch selection"));
            }
            let id = trees.leaf(ObjectKind::Blob, &choice.data)?;
            updates.push(&choice.name, Action::Stage(0, id, choice.mode, Default::default(), Default::default()));
        }
        trees.publish(ctx, snapshot, updates, rules, || Ok(Vec::new())).map_err(after_input)?;
        return Ok(ExitStatus::Success);
    }
    install(ctx, &objects, snapshot, choices, work, destination).map_err(after_input)?;
    Ok(ExitStatus::Success)
}

fn after_input(err: Error) -> Error {
    if matches!(err.reason(), fori_core::Reason::Unsupported(_)) { Error::invalid(err.to_string()) } else { err }
}

pub(crate) struct StashOptions<'a> {
    pub unified: Unified<'a>,
    pub manual: bool,
    pub quiet: bool,
}

pub(crate) fn stash<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    snapshot: Snapshot<H>,
    spec: Pathspec,
    StashOptions { unified, manual, quiet }: StashOptions<'_>,
    base: Id<H>,
    publish: impl FnOnce(&mut Context<'_>, Option<Id<H>>, Id<H>) -> Result<Option<Vec<OsString>>>,
) -> Result<ExitStatus> {
    let work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    // The selectable patch is HEAD -> disk, not index -> disk. Build the
    // saved work tree from HEAD even for staged paths outside the pathspec.
    let mut originals = std::collections::BTreeMap::new();
    fori_diff::staged(&Store(objects), Some(base), &snapshot.index, fori_diff::Intent::Show, |change| {
        if change.unmerged
            || change.before.into_iter().chain(change.after).any(|item| !matches!(item.mode, 0o100644 | 0o100755))
        {
            return Err(Error::unsupported("interactive stash staged mode"));
        }
        if spec.matches(change.path, None)? && change.before.map(|v| v.mode) != change.after.map(|v| v.mode) {
            return Err(Error::unsupported("interactive stash selected addition, deletion or mode"));
        }
        originals.insert(change.path.to_vec(), change.before);
        Ok(())
    })?;
    crate::merge::preflight::checked_index(ctx, &snapshot.index, false)?;
    let (files, updates) = collect(ctx, objects, &snapshot, Some(&work), Destination::Stash, spec, Some(base))?;
    if files.is_empty() {
        if !updates.is_empty() {
            LockedIndex::reserve(ctx, &snapshot)?.bind(snapshot)?.check(ctx, updates)?.publish(ctx)?;
        }
        if !quiet {
            ctx.line(b"No local changes to save")?;
        }
        return Ok(ExitStatus::Success);
    }
    let Some(choices) = interact(ctx, objects, (files, None), Destination::Stash, unified, manual, Paint::default())
        .map_err(after_input)?
    else {
        return Ok(ExitStatus::Failure);
    };
    let reservation = LockedIndex::reserve(ctx, &snapshot).map_err(after_input)?;
    let mut edits = std::collections::BTreeMap::new();
    let mut cursor = snapshot.index.cursor();
    for (path, &original) in &originals {
        let edit = match original {
            None => fori_index::Edit::Remove(path),
            Some(item) => fori_index::Edit::Put(fori_index::Entry {
                path,
                id: item.id,
                mode: item.mode,
                stage: 0,
                flags: Default::default(),
                stat: Default::default(),
            }),
        };
        edits.insert(path.as_slice(), edit);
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
    let snapshot = if updates.is_empty() && snapshot.index.extension(b"TREE") == Some(&cache) {
        drop(reservation);
        snapshot
    } else {
        let mut index = reservation.bind(snapshot)?.check(ctx, updates).map_err(after_input)?;
        index.prime(ctx, &cache).map_err(after_input)?;
        index.publish(ctx).map_err(after_input)?;
        let updated = Snapshot::<H>::read(&ctx.repo.layout.index_file).map_err(after_input)?;
        if fori_diff::trees_from_index(&Store(objects), &updated.index).map_err(after_input)? != index_tree {
            return Err(Error::invalid("index changed while refreshing stash"));
        }
        updated
    };
    let reset = publish(ctx, (!choices.is_empty()).then_some(tree), index_tree).map_err(after_input)?;
    if choices.is_empty() {
        if !quiet {
            eprintln!("No changes selected");
        }
        return Ok(ExitStatus::Failure);
    }
    install(ctx, objects, snapshot, choices, Some(work), Destination::Stash).map_err(after_input)?;
    if let Some(args) = reset {
        return crate::reset::run(ctx, &args).map_err(after_input);
    }
    Ok(ExitStatus::Success)
}

pub(crate) fn binary_change(
    ctx: &Context<'_>,
    diff: fori_repo::Attribute<'_>,
    before: &[u8],
    after: &[u8],
) -> Result<bool> {
    use fori_repo::Attribute;
    let configured = match diff {
        Attribute::Set => Some(false),
        Attribute::Unset => Some(true),
        Attribute::Value(driver) => {
            let config = &ctx.repo.config;
            let value = if let Ok(name) = std::str::from_utf8(driver) {
                config.raw(&format!("diff.{name}.binary"))
            } else {
                let key = [b"diff.".as_slice(), driver, b".binary"].concat();
                config.entries().rev().find(|(_, k, _)| *k == key).map(|(_, _, v)| v)
            };
            value.map(fori_repo::config_boolean).transpose()?
        }
        Attribute::Unspecified => None,
    };
    Ok(configured.unwrap_or_else(|| before.len().max(after.len()) > 512 << 20 || is_binary(before) || is_binary(after)))
}

// Skipped records occupy both a navigation position and lines in the display filter.
enum Slot<H: HashKind> {
    Selectable(Box<File<H>>),
    Binary(Vec<u8>, Option<Item<H>>, Item<H>),
    Unmerged(Vec<u8>),
}

impl<H: HashKind> Slot<H> {
    fn selectable(&self) -> Option<&File<H>> {
        match self {
            Self::Selectable(file) => Some(file),
            _ => None,
        }
    }
}

type Slots<H> = Vec<Slot<H>>;

fn collect<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    snapshot: &Snapshot<H>,
    work: Option<&Worktree>,
    destination: Destination,
    spec: Pathspec,
    tree: Option<Id<H>>,
) -> Result<(Slots<H>, Updates<H>)> {
    working::check_write_config(ctx)?;
    let mut updates = Updates::for_image(snapshot);
    let roots = crate::checkout_index::promised(ctx, objects, || Ok(tree.into_iter().collect()))?;
    let objects = roots.as_ref().unwrap_or(objects);
    let leaves = if snapshot.index.extension(b"sdir").is_some() {
        Leaves::explicit(&Store(objects), tree, &snapshot.index)?
    } else {
        Leaves::read(&Store(objects), tree)?
    };
    let refreshed = crate::checkout_index::promised(ctx, objects, || {
        let mut ids = Vec::new();
        let mut pos = 0;
        while let Some((name, item)) = leaves.get(pos)? {
            if matches!(item.mode, 0o100644 | 0o100755) && spec.matches(name, None)? {
                ids.push(item.id);
            }
            pos += 1;
        }
        let mut cursor = snapshot.index.cursor();
        while let Some(entry) = cursor.advance()? {
            if entry.stage == 0 && matches!(entry.mode, 0o100644 | 0o100755) && spec.matches(entry.path, None)? {
                ids.push(entry.id);
            }
        }
        Ok(ids)
    })?;
    let objects = refreshed.as_ref().unwrap_or(objects);
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &snapshot.index, |id, buf| objects.read(id, buf).map(|_| ()))?;
    working::preflight_racy(snapshot, &mut cleaner)?;
    let policy = working::policy(ctx)?;
    let mut conflicted_rules = false;
    for slot in snapshot.index.conflicts() {
        let path = snapshot.index.path(slot)?;
        conflicted_rules |= path == b".gitattributes" || path.ends_with(b"/.gitattributes");
    }
    let mut cursor = snapshot.index.cursor();
    let mut current = cursor.advance()?;
    let mut pos = 0usize;
    let mut base = leaves.get(pos)?;
    let style = (destination != Destination::Stash)
        .then(|| Style::parse(ctx.repo.config.get("core.whitespace").unwrap_or_default()))
        .transpose()?;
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
        let unmerged = e.is_some_and(|entry| entry.stage != 0);
        if unmerged {
            // Only a tree-to-worktree diff can offer the pending resolution as a hunk.
            let mut regular = e.is_some_and(|entry| matches!(entry.mode, 0o100644 | 0o100755));
            while let Some(entry) = current.filter(|next| next.path == name) {
                regular &= matches!(entry.mode, 0o100644 | 0o100755);
                current = cursor.advance()?;
            }
            if destination == Destination::Stash || !spec.matches(name, None)? {
                continue;
            }
            if work.is_none() || tree.is_none() {
                files.push(Slot::Unmerged(name.to_vec()));
                continue;
            }
            if !regular {
                return Err(Error::unsupported("interactive unmerged mode change"));
            }
        } else if e.is_some_and(|e| e.mode == fori_diff::DIRECTORY) || !spec.matches(name, None)? {
            continue;
        }
        // Never use a conflict stage as a clean stat, comparison blob or refresh target.
        let e = e.filter(|_| !unmerged);
        let index = e.map(|v| Item { mode: v.mode, id: v.id });
        let intent = e.is_some_and(|entry| entry.flags.intent_to_add);
        if intent && old.is_some() {
            return Err(Error::unsupported("interactive intent-to-add with a source entry"));
        }
        if destination == Destination::Work && tree.is_none() {
            old = index;
        }
        let mut new = index;
        let mut after = Vec::new();
        let mut stat = None;
        let mut recipe = (None, None);
        let mut input_eol = "";
        let mut unconfigured_filter = false;
        let skipped = e.is_some_and(|entry| entry.flags.skip_worktree);
        if let Some(work) = &work
            && !skipped
        {
            let path = RepoPath::new(name)?;
            stat = work.stat(path)?;
            if intent && stat.is_some() {
                // diff-files shows a present placeholder as an addition, but a
                // missing one as a deletion of the indexed empty blob.
                old = None;
                if cleaner.would_convert(name)? {
                    return Err(Error::unsupported("converted interactive intent-to-add"));
                }
            }
            if old == index
                && let (Some(entry), Some(file)) = (e, stat)
                && crate::add::patch::unchanged(entry, file, snapshot.timestamp(), policy)
            {
                continue;
            }
            if destination == Destination::Stash {
                if cleaner.would_convert(name)? {
                    let attrs = cleaner.attributes(name, false)?;
                    use fori_repo::Attribute;
                    if attrs.get(b"eol") != Attribute::Value(b"lf")
                        || attrs.get(b"ident") == Attribute::Set
                        || matches!(attrs.get(b"filter"), Attribute::Value(_))
                        || attrs.get(b"working-tree-encoding") != Attribute::Unspecified
                    {
                        return Err(Error::unsupported("interactive converted stash path"));
                    }
                }
            } else {
                let config = &ctx.repo.policies()?.conversion;
                let attrs = cleaner.checkout_attributes(name)?;
                recipe = checkout_index::recipe(&attrs, config)?;
                input_eol = fori_work::eol_attr(&attrs);
                unconfigured_filter =
                    recipe.1.is_none() && matches!(attrs.get(b"filter"), fori_repo::Attribute::Value(_));
                if conflicted_rules && recipe.1.is_some() {
                    return Err(Error::unsupported("interactive filter with conflicted attributes"));
                }
                if recipe.1.as_deref().and_then(|n| config.driver(n)).is_some_and(|d| d.process.is_some()) {
                    return Err(Error::unsupported("interactive process filter"));
                }
            }
            if let Some(file) = stat {
                if (!unmerged && index.is_none()) || file.mode & 0o170000 != 0o100000 {
                    return Err(Error::unsupported("interactive converted or obstructed path"));
                }
                let mode = working::mode(&file, index.or(old).map(|v| v.mode), policy)?;
                // Refuse before reading through a clean driver that cannot be replayed at refresh.
                if old.is_some_and(|item| item.mode != mode)
                    && let Some(driver) = &recipe.1
                    && !optional_output_filter(&ctx.repo.policies()?.conversion, driver)
                {
                    return Err(Error::unsupported("interactive mode change"));
                }
                let read = cleaner.read(name, &file, &mut after)?;
                if read.stat != file || read.filter_ran && work.stat(path)? != stat {
                    return Err(Error::invalid("file changed during patch preparation"));
                }
                if destination == Destination::Stash && read.stat.stat.size as usize != after.len() {
                    return Err(Error::unsupported("interactive line ending conversion"));
                }
                new = Some(Item { mode, id: hash_object::<H>(ObjectKind::Blob, &after)? });
                // A previous reverse patch can leave a clean file with stale index stats.
                if destination == Destination::Stash
                    && new == index
                    && let Some(entry) = e
                    && !entry.stat.matches(&file.stat, policy)
                {
                    updates.push(name, Action::Refresh(file.stat));
                }
            } else {
                new = None;
            }
        }
        if old == new {
            continue;
        }
        if skipped
            && let Some(work) = &work
            && work.stat(RepoPath::new(name)?)?.is_some()
        {
            return Err(Error::unsupported("materialized interactive sparse path"));
        }
        let mode_change = old.zip(new).is_some_and(|(a, b)| a.mode != b.mode);
        if old.into_iter().chain(new).any(|v| !matches!(v.mode, 0o100644 | 0o100755))
            || mode_change && (destination == Destination::Stash || unmerged || skipped || intent)
        {
            return Err(Error::unsupported("interactive mode change"));
        }
        let mut before = Vec::new();
        if let Some(old) = old {
            objects.read(&old.id, &mut before)?;
        }
        if (work.is_none() || skipped)
            && let Some(new) = new
        {
            objects.read(&new.id, &mut after)?;
        }
        let structural = old.is_none() != new.is_none();
        if unmerged && structural {
            return Err(Error::unsupported("interactive unmerged addition or deletion"));
        }
        let (binary, whitespace) = if destination == Destination::Stash {
            (is_binary(&before) || is_binary(&after), None)
        } else {
            let attrs = cleaner.indexed_attributes(name)?;
            let binary = binary_change(ctx, attrs.get(b"diff"), &before, &after)?;
            (binary, style.map(|s| s.resolve(attrs.get(b"whitespace"))).transpose()?)
        };
        // Identical blobs have no binary patch, only the executable-bit decision.
        let binary = binary && !(mode_change && before == after);
        if binary && destination != Destination::Stash && !mode_change {
            // A binary notice alone is not selectable, but a deletion or mode change is.
            let (from, to) = if destination.forward() { (new, old) } else { (old, new) };
            if let Some(to) = to {
                files.push(Slot::Binary(name.to_vec(), from, to));
                continue;
            }
            if let Some(name) = &recipe.1
                && !optional_output_filter(&ctx.repo.policies()?.conversion, name)
            {
                return Err(Error::unsupported("driver-filtered interactive binary deletion"));
            }
        } else if !mode_change && (binary || before == after && (!structural || destination == Destination::Stash)) {
            return Err(Error::unsupported("interactive binary or empty change"));
        }
        let index = if !matches!(destination, Destination::Both | Destination::ApplyBoth) {
            IndexCheck::NotNeeded
        } else if unmerged {
            IndexCheck::Unmerged
        } else if binary
            && new.is_none()
            && let Some(entry) = index
        {
            if old.is_none_or(|item| item.mode != entry.mode) {
                return Err(Error::unsupported("interactive unstaged mode change"));
            }
            // Reversing a deletion creates a file, even if the index already has the source blob.
            IndexCheck::Exists { refresh: old == index }
        } else if new != index {
            let Some(entry) = index.filter(|entry| {
                new.is_some_and(|item| {
                    item.mode == entry.mode || mode_change && matches!(entry.mode, 0o100644 | 0o100755)
                })
            }) else {
                return Err(Error::unsupported("interactive unstaged addition, deletion or mode"));
            };
            let mut bytes = Vec::new();
            crate::merge::read_blob(objects, entry.id, &mut bytes)?;
            IndexCheck::Different { bytes, mode: entry.mode }
        } else {
            IndexCheck::NotNeeded
        };
        if destination.forward() {
            std::mem::swap(&mut old, &mut new);
            std::mem::swap(&mut before, &mut after);
        }
        files.push(Slot::Selectable(Box::new(File {
            name: name.to_vec(),
            old,
            new,
            stat,
            recipe,
            input_eol,
            unconfigured_filter,
            index,
            binary,
            whitespace,
            before,
            after,
        })));
    }
    Ok((files, updates))
}

// Apply reports positions in the selected plain patch, not in the filtered display.
#[derive(Default)]
pub(crate) struct WhitespaceErrors {
    details: Vec<u8>,
    pub(crate) count: usize,
    corrected: usize,
    squelched: bool,
}

impl WhitespaceErrors {
    pub(crate) fn append(
        &mut self,
        rules: &Rules,
        (source, header_lines): (&[u8], usize),
        hunks: &[u8],
        forward: bool,
        blank: bool,
        all: bool,
    ) -> Result<()> {
        let errors = self;
        if rules.whitespace == Whitespace::Ignore {
            return Ok(());
        }
        let added = if forward { b'+' } else { b'-' };
        let first = header_lines + 1;
        let mut eof = None;
        let mut crlf = false;
        let mut cr_only = 0;
        let preimage = if forward { b'-' } else { b'+' };
        let mut record = |number: usize, message: &str, text: &[u8]| -> Result<()> {
            errors.count += 1;
            if all || errors.count <= 5 {
                errors.details.extend_from_slice(source);
                writeln!(errors.details, ":{number}: {message}.").map_err(output_error)?;
                // apply compensates for the missing terminator only when reporting incomplete-line.
                if text.ends_with(b"\n") {
                    errors.details.extend_from_slice(text);
                } else {
                    if rules.style.incomplete() {
                        errors.details.extend_from_slice(text);
                    } else if let Some((_, body)) = text.split_last() {
                        errors.details.extend_from_slice(body);
                    }
                    errors.details.push(b'\n');
                }
            } else {
                errors.squelched = true;
            }
            Ok(())
        };
        let mut lines = hunks.split_inclusive(|&b| b == b'\n').enumerate().peekable();
        while let Some((i, line)) = lines.next() {
            let incomplete = lines.peek().is_some_and(|(_, next)| next.starts_with(b"\\ "));
            let line = if incomplete { line.strip_suffix(b"\n").unwrap_or(line) } else { line };
            let Some(text) = line.strip_prefix(&[added]) else {
                let context = line.starts_with(b" ");
                if line.starts_with(&[preimage]) || context {
                    crlf |= line.ends_with(b"\r\n");
                }
                if !context || !line.trim_ascii().is_empty() {
                    eof = None;
                }
                continue;
            };
            if text.trim_ascii().is_empty() {
                eof.get_or_insert(first + i);
            } else {
                eof = None;
            }
            let message = rules.style.describe(text, crlf);
            if !message.is_empty() {
                record(first + i, &message, text)?;
                // Reverse parsing can diagnose a CR before seeing the removed CRLF line.
                errors.corrected += 1;
                if text.ends_with(b"\r\n") && rules.style.describe(text, true).is_empty() {
                    cr_only += 1;
                }
            }
        }
        if blank
            && (rules.whitespace != Whitespace::Error || errors.corrected == 0)
            && let Some(line) = eof
        {
            record(line, "new blank line at EOF", b"+\n")?;
        }
        if crlf {
            errors.corrected -= cr_only;
        }
        Ok(())
    }

    pub(crate) fn report(&self, policy: Whitespace) -> Result<()> {
        let count = self.count;
        if count == 0 {
            return Ok(());
        }
        let mut err = io::stderr().lock();
        err.write_all(&self.details).map_err(output_error)?;
        if self.squelched {
            let plural = if count == 6 { "" } else { "s" };
            writeln!(err, "warning: squelched {} whitespace error{plural}", count - 5).map_err(output_error)?;
        }
        if policy == Whitespace::Fix && self.corrected > 0 {
            let plural = if self.corrected == 1 { "" } else { "s" };
            writeln!(err, "warning: {} line{plural} applied after fixing whitespace errors.", self.corrected)
        } else {
            let action = if count == 1 { "line adds" } else { "lines add" };
            let level = if policy == Whitespace::Error { "error" } else { "warning" };
            writeln!(err, "{level}: {count} {action} whitespace errors.")
        }
        .map_err(output_error)
    }
}

fn worktree_fallback(ctx: &mut Context<'_>, input: &mut impl io::BufRead, paint: &Paint) -> Result<bool> {
    let colours = ctx.colour("interactive")?;
    let prompt =
        [colours.slot("prompt", b"\x1b[1;34m"), b"Apply them to the worktree anyway? ", colours.reset()].concat();
    paint.error(ctx.out, &[b"The selected hunks do not apply to the index!"])?;
    if crate::add::patch::answer(ctx.out, input, &prompt)? == b'y' {
        return Ok(true);
    }
    paint.error(ctx.out, &[b"Nothing was applied.\n"])?;
    Ok(false)
}

pub(crate) fn index_failure(path: &[u8], position: Option<usize>) -> Result<()> {
    let mut err = io::stderr().lock();
    if let Some(line) = position {
        err.write_all(b"error: patch failed: ")
            .and_then(|()| err.write_all(path))
            .and_then(|()| writeln!(err, ":{line}"))
            .map_err(output_error)?;
    } else {
        writeln!(err, "error: removal patch leaves file contents").map_err(output_error)?;
    }
    patch_failure(&mut err, path)
}

fn mode_warning(path: &[u8], actual: u32, expected: u32) -> Result<()> {
    if actual == expected {
        return Ok(());
    }
    let mut err = io::stderr().lock();
    err.write_all(b"warning: ")
        .and_then(|()| err.write_all(path))
        .and_then(|()| writeln!(err, " has type {actual:o}, expected {expected:o}"))
        .map_err(output_error)
}

fn patch_failure(err: &mut impl Write, path: &[u8]) -> Result<()> {
    err.write_all(b"error: ")
        .and_then(|()| err.write_all(path))
        .and_then(|()| err.write_all(b": patch does not apply\n"))
        .map_err(output_error)
}

pub(crate) struct CheckoutEdit<'a> {
    path: &'a [u8],
    image: &'a [u8],
    header: &'a [u8],
    forward: bool,
    removal: bool,
    rules: Rules,
    all: bool,
}

impl<H: HashKind> File<H> {
    fn mixed_header_lines(&self) -> Option<usize> {
        let (a, b) = self.old.zip(self.new)?;
        // A binary notice replaces the pair of --- and +++ labels.
        (a.mode != b.mode && a.id != b.id).then_some(if self.binary { 5 } else { 6 })
    }

    fn binary_fallback(&self, full: bool, forward: bool) -> Result<bool> {
        let path = &self.name;
        if let IndexCheck::Different { bytes, mode } = &self.index
            && let (Some(old), Some(new)) = (self.old, self.new)
        {
            let (current, expected) = if forward { (old, &self.before) } else { (new, &self.after) };
            mode_warning(path, *mode, current.mode)?;
            if full && bytes == expected {
                // The content check passed; applying to the index repeats the mode warning.
                mode_warning(path, *mode, current.mode)?;
                return Ok(false);
            }
        }
        if matches!(self.index, IndexCheck::Exists { .. }) {
            let mut err = io::stderr().lock();
            err.write_all(b"error: ")
                .and_then(|()| err.write_all(path))
                .and_then(|()| err.write_all(b": already exists in index\n"))
                .map_err(output_error)?;
        } else if !full {
            short_binary_error(path, false)?;
        } else if let IndexCheck::Different { bytes, .. } = &self.index {
            let actual = hash_object::<H>(ObjectKind::Blob, bytes)?;
            let mut err = io::stderr().lock();
            err.write_all(b"error: the patch applies to '")
                .and_then(|()| err.write_all(path))
                .and_then(|()| writeln!(err, "' ({actual}), which does not match the current contents."))
                .map_err(output_error)?;
            patch_failure(&mut err, path)?;
        } else {
            return Ok(false);
        }
        // Checkout checks both destinations before offering a worktree-only retry.
        if !full {
            short_binary_error(path, false)?;
        }
        Ok(true)
    }

    fn edit<'a>(
        &'a self,
        destination: Destination,
        header: &'a [u8],
        whitespace: Whitespace,
        all: bool,
    ) -> Edit<'a, H> {
        if destination == Destination::Stash {
            return Edit::Restore(&self.before);
        }
        let forward = destination.forward();
        Edit::Checkout(CheckoutEdit {
            path: &self.name,
            image: if forward { &self.before } else { &self.after },
            header,
            forward,
            removal: if forward { self.new.is_none() } else { self.old.is_none() },
            rules: Rules { whitespace, style: self.whitespace.unwrap_or_default(), ..Rules::default() },
            all,
        })
    }
}

impl CheckoutEdit<'_> {
    pub(crate) fn edited(&self, pieces: &mut Pieces, draft: &[u8]) -> Result<bool> {
        let accepted = pieces.edited_with(
            draft,
            |text, draft| {
                if !crate::add::patch::prepare_hunk(text, draft)
                    || !text.split(|&b| b == b'\n').any(|line| matches!(line.first(), Some(b'+' | b'-')))
                {
                    return Err(Error::invalid("invalid edited hunk"));
                }
                Ok(true)
            },
            |pieces| self.check(pieces),
        );
        match accepted {
            Ok(true) => return Ok(true),
            Ok(false) => (),
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => {
                let line = self.header.iter().filter(|&&b| b == b'\n').count() + 2;
                eprintln!("error: corrupt patch at <stdin>:{line}");
            }
            Err(e) => return Err(e),
        }
        eprintln!("error: 'git apply --cached' failed");
        Ok(false)
    }

    fn check(&self, pieces: &Pieces) -> Result<bool> {
        // Check the assembled choices against the same pinned side and coordinates as publication.
        let hunks = if self.forward { pieces.assemble()? } else { pieces.assemble_reverse()? };
        let (data, blank) =
            match crate::apply::selected_with_rules(self.image, &hunks, !self.forward, true, &self.rules)? {
                Ok(result) => result,
                Err(position) => {
                    index_failure(self.path, Some(position))?;
                    return Ok(false);
                }
            };
        if self.removal && !data.is_empty() {
            index_failure(self.path, None)?;
            return Ok(false);
        }
        let lines = memchr::memchr_iter(b'\n', self.header).count() + 2 * usize::from(pieces.mode_selected());
        let mut errors = WhitespaceErrors::default();
        errors.append(&self.rules, (b"<stdin>", lines), &hunks, self.forward, blank, self.all)?;
        let policy = self.rules.whitespace;
        errors.report(if policy == Whitespace::Fix { Whitespace::Warn } else { policy })?;
        Ok(policy != Whitespace::Error || errors.count == 0)
    }
}

// The filter sees the mode pair after diff --git. The prompt puts it after
// the index line and text labels or binary notice.
fn filter_mode_header(rendered: &mut [u8], lines: usize) -> Result<()> {
    let mut ends = memchr::memchr_iter(b'\n', rendered).map(|i| i + 1);
    let missing = || Error::invalid("incomplete mode change header");
    let start = ends.next().ok_or_else(missing)?;
    let labels = ends.nth(lines - 4).ok_or_else(missing)?;
    let end = ends.nth(1).ok_or_else(missing)?;
    rendered[start..end].rotate_left(labels - start);
    Ok(())
}

// Git regenerates recognizable ranges from the actual hunk, but retains a
// filter's suffix (or its entire replacement if no range remains).
fn restore_ranges(pieces: &mut Pieces, color: &[u8]) {
    fn end(line: &[u8]) -> Option<usize> {
        let line = line.split(|&b| b == b'\n').next()?;
        let start = memchr::memmem::find(line, b"@@ -")? + 4;
        Some(start + memchr::memmem::find(&line[start..], b" @@")? + 3)
    }
    for (raw, display) in pieces.displayed_hunks() {
        if raw.starts_with(b"@@ -")
            && let (Some(a), Some(b)) = (end(raw), end(display))
            && display[..b].strip_prefix(color) != Some(&raw[..a])
        {
            display.splice(..b, color.iter().chain(&raw[..a]).copied());
        }
    }
}

fn interact<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    (files, refresh): (Slots<H>, Option<&fori_index::Image<H>>),
    destination: Destination,
    mut unified: Unified<'_>,
    manual: bool,
    mut paint: Paint,
) -> Result<Option<Vec<Replacement<H>>>> {
    let minimum = revision::minimum(&ctx.repo.config, objects)?;
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut input = io::stdin().lock();
    let mut workspace = Workspace::default();
    let mut choices = Vec::new();
    // Collection already applied diff attributes, which can force text even with NULs.
    unified.force_text = true;
    let option = (destination != Destination::Stash).then(|| ctx.repo.config.get("apply.whitespace")).flatten();
    let whitespace = option.map(crate::apply::whitespace).transpose()?.unwrap_or_default();
    let explicit = option.is_some();
    let all = option == Some(b"error-all");
    let both = matches!(destination, Destination::Both | Destination::ApplyBoth);
    let check_policy = if explicit { whitespace } else { Whitespace::Ignore };
    let finish_attempt = |ctx: &mut Context<'_>| -> Result<()> {
        if let Some(index) = refresh {
            crate::stage::needs_merge(ctx.out, index)?;
        }
        if !manual {
            ctx.line(b"")?;
        }
        Ok(())
    };
    enum Body {
        Text,
        Empty,
        Binary { full: bool },
    }
    let file_header =
        |path: &[u8], before: Option<Item<H>>, after: Option<Item<H>>, binary: bool, empty: bool| -> Result<_> {
            let old = before.map_or_else(Id::<H>::null, |v| v.id);
            let new = after.map_or_else(Id::<H>::null, |v| v.id);
            let (from, to) = if destination.forward() { (b"b/", b"a/") } else { (b"a/", b"b/") };
            let from = patch_name(from, path, high);
            let to = patch_name(to, path, high);
            let mut header = [b"diff --git ".as_slice(), &from, b" ", &to, b"\n"].concat();
            if let (None, Some(item)) = (before, after) {
                writeln!(header, "new file mode {:o}", item.mode).map_err(output_error)?;
            }
            if let (Some(item), None) = (before, after) {
                writeln!(header, "deleted file mode {:o}", item.mode).map_err(output_error)?;
            }
            if old == new {
                return Ok((header, false));
            }
            header.extend_from_slice(b"index ");
            let (old_hex, new_hex) = (old.hex(), new.hex());
            let left = revision::abbreviated(objects, old, &old_hex, minimum)?;
            let right = revision::abbreviated(objects, new, &new_hex, minimum)?;
            header.extend_from_slice(left);
            header.extend_from_slice(b"..");
            header.extend_from_slice(right);
            if let (Some(item), Some(other)) = (before, after)
                && item.mode == other.mode
            {
                write!(header, " {:o}", item.mode).map_err(output_error)?;
            }
            header.push(b'\n');
            let from = before.map(|_| from.as_slice());
            let to = after.map(|_| to.as_slice());
            if binary {
                for part in [
                    b"Binary files ".as_slice(),
                    from.unwrap_or(b"/dev/null"),
                    b" and ",
                    to.unwrap_or(b"/dev/null"),
                    b" differ\n",
                ] {
                    header.extend_from_slice(part);
                }
            } else if !empty {
                patch_labels(&mut header, from, to);
            }
            Ok((header, left == old_hex.as_bytes() && right == new_hex.as_bytes()))
        };
    let mut prepare = |ctx: &Context<'_>, file: &File<H>, paint: &mut Paint| -> Result<_> {
        paint.set_style(file.whitespace.unwrap_or_default());
        let mut patch = Vec::new();
        let empty = file.before.is_empty() && file.after.is_empty();
        let (mut header, full) = file_header(&file.name, file.old, file.new, file.binary, empty)?;
        let body = if file.binary {
            Body::Binary { full }
        } else if empty {
            Body::Empty
        } else {
            workspace.unified(&file.before, &file.after, unified, &mut patch)?;
            Body::Text
        };
        let mode = file
            .old
            .zip(file.new)
            .filter(|(a, b)| a.mode != b.mode)
            .map(|(a, b)| format!("old mode {:o}\nnew mode {:o}\n", a.mode, b.mode).into_bytes());
        let mut pieces =
            Pieces::new(&patch, mode, destination.prompt(file.old.is_none(), file.new.is_none()), file.new.is_some());
        pieces.set_mode_prompt(destination.mode_prompt());
        if !paint.has_filter() {
            pieces.decorate(ctx, paint, &mut header)?;
        }
        Ok((header, pieces, body))
    };
    // Manual navigation can revisit any file. Assemble the saved and reversed
    // patches only after the final visit, from the same observed file images.
    let mut pending = Vec::new();
    if manual || paint.has_filter() {
        let mut rendered = Vec::new();
        for file in &files {
            let slot = match file {
                Slot::Selectable(file) => {
                    let (header, mut pieces, body) = prepare(ctx, file, &mut paint)?;
                    if paint.has_filter() {
                        let start = rendered.len();
                        pieces.render(&paint, &header, &mut rendered);
                        if let Some(count) = file.mixed_header_lines() {
                            filter_mode_header(&mut rendered[start..], count)?;
                        }
                    }
                    Some((header, pieces, body))
                }
                Slot::Binary(name, old, new) => {
                    if paint.has_filter() {
                        let (header, _) = file_header(name, *old, Some(*new), true, false)?;
                        rendered.extend_from_slice(&paint.render(&header));
                    }
                    None
                }
                Slot::Unmerged(name) => {
                    if paint.has_filter() {
                        if name.contains(&b'\n') {
                            return Err(Error::unsupported("interactive filtered multiline conflict name"));
                        }
                        rendered.extend_from_slice(b"* Unmerged path ");
                        rendered.extend_from_slice(name);
                        rendered.push(b'\n');
                    }
                    None
                }
            };
            if rendered.len() > 128 * 1024 * 1024 {
                return Err(Error::invalid("interactive diff too large"));
            }
            pending.push(slot);
        }
        // A stateful filter sees the entire diff once, even if the user quits at the first prompt.
        if paint.has_filter() {
            let count = rendered.iter().filter(|&&b| b == b'\n').count();
            let mut filtered = match paint.filter(ctx, rendered) {
                Ok(bytes) => bytes,
                Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => {
                    eprintln!("error: {e}");
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            if !filtered.ends_with(b"\n") {
                filtered.push(b'\n');
            }
            if filtered.iter().filter(|&&b| b == b'\n').count() != count {
                eprintln!("error: mismatched output from interactive.diffFilter");
                eprintln!("hint: Your filter must maintain a one-to-one correspondence");
                eprintln!("hint: between its input and output lines.");
                return Ok(None);
            }
            let colors = ctx.colour("diff")?;
            let mut lines = filtered.split_inclusive(|&b| b == b'\n');
            for (file, slot) in files.iter().zip(&mut pending) {
                if let (Slot::Selectable(file), Some((header, pieces, _))) = (file, slot) {
                    if let Some(count) = file.mixed_header_lines() {
                        let mut prefix: Vec<_> = lines.by_ref().take(count).collect();
                        if prefix.len() != count {
                            return Err(Error::invalid("missing filtered mode header"));
                        }
                        prefix[1..].rotate_left(2);
                        pieces.accept_display(header, &mut prefix.into_iter().chain(&mut lines))?;
                    } else {
                        pieces.accept_display(header, &mut lines)?;
                    }
                    // A deletion is a single metadata decision, not a parsed range.
                    if file.new.is_some() {
                        restore_ranges(pieces, colors.slot("frag", b"\x1b[36m"));
                    }
                } else {
                    // Binary modifications have a diff header, index line and notice.
                    let count = match file {
                        Slot::Binary(_, old, _) => 3 + usize::from(old.is_none()),
                        _ => 1,
                    };
                    lines.nth(count - 1).ok_or_else(|| Error::invalid("missing filtered patch lines"))?;
                }
            }
            if lines.next().is_some() {
                return Err(Error::invalid("unexpected filtered patch lines"));
            }
            if files.iter().all(|slot| matches!(slot, Slot::Binary(..))) {
                paint.error(ctx.out, &[b"Only binary files changed."])?;
            }
        }
    }
    if manual {
        let mut pos = 0;
        while let Some(slot) = files.get(pos) {
            let Some(file) = slot.selectable() else {
                pos += 1;
                continue;
            };
            let (header, pieces, _) = pending
                .get_mut(pos)
                .and_then(Option::as_mut)
                .ok_or_else(|| Error::invalid("missing patch selection"))?;
            ctx.out.write_all(header).map_err(output_error)?;
            let source = file.edit(destination, header, check_policy, all);
            let Some(next) = pieces.visit(ctx, &mut input, source, pos, files.len())? else {
                break;
            };
            pos = next;
        }
    }
    let mut pending = pending.into_iter().flatten();
    for slot in files {
        let Slot::Selectable(file) = slot else { continue };
        let mode_patch = file.stat.is_some() && file.old.zip(file.new).is_some_and(|(a, b)| a.mode != b.mode);
        let path = &file.name;
        let (header, mut pieces, body) = match pending.next() {
            Some(prepared) => prepared,
            None => prepare(ctx, &file, &mut paint)?,
        };
        let quit = if manual {
            false
        } else {
            ctx.out.write_all(&header).map_err(output_error)?;
            pieces.interact(&ctx.repo, ctx.out, &mut input, file.edit(destination, &header, check_policy, all))?
        };
        // Stash builds a forward patch for the saved tree, then reverses
        // that same patch. Checkout and reset select in reverse directly.
        let forward = destination.forward();
        let hunks = if destination == Destination::Stash || forward {
            pieces.assemble()?
        } else {
            pieces.assemble_reverse()?
        };
        // A header-only decision can change existence without any text hunks.
        if let Body::Binary { full } = body
            && pieces.any_selected()
        {
            let fallback = both && file.binary_fallback(full, forward)?;
            if fallback && !worktree_fallback(ctx, &mut input, &paint)? {
                finish_attempt(ctx)?;
                if quit {
                    break;
                }
                continue;
            }
            if full {
                let old = file.old.ok_or_else(|| Error::invalid("missing binary preimage"))?;
                if hash_object::<H>(ObjectKind::Blob, &file.before)? != old.id {
                    return Err(Error::invalid("binary patch object changed"));
                }
                if let Some(new) = file.new
                    && hash_object::<H>(ObjectKind::Blob, &file.after)? != new.id
                {
                    return Err(Error::invalid("binary patch object changed"));
                }
                let (current, target, data) =
                    if forward { (file.old, file.new, file.after) } else { (file.new, file.old, file.before) };
                let mode = target.map_or(0, |item| item.mode);
                // On fallback a smudge can change the bytes. Leave the original index entry
                // untouched until the converted output has proved it can refresh that entry.
                let work_only = fallback
                    && (file.recipe.1.is_some() || !matches!(file.index, IndexCheck::Exists { refresh: true }));
                choices.push(Replacement {
                    name: file.name,
                    before: file.stat.zip(current),
                    recipe: file.recipe,
                    input_eol: file.input_eol,
                    unconfigured_filter: file.unconfigured_filter,
                    mode,
                    mode_patch,
                    index_mode: mode,
                    data,
                    saved: None,
                    work_only,
                    allow_same: false,
                    index_data: None,
                });
            } else {
                short_binary_error(path, !both)?;
            }
            finish_attempt(ctx)?;
        } else if pieces.mode_selected() || !hunks.is_empty() || matches!(body, Body::Empty) && pieces.any_selected() {
            if matches!(destination, Destination::ApplyBoth | Destination::Both)
                && file.stat.is_none()
                && file.old.is_some()
                && file.new.is_some()
            {
                if crate::sparse_checkout::advise_expansion(ctx)? {
                    crate::sparse_checkout::expansion_advice(ctx);
                }
                eprintln!("error: {}: No such file or directory", String::from_utf8_lossy(path));
                ctx.out.write_all(&header).map_err(output_error)?;
                ctx.out.write_all(&hunks).map_err(output_error)?;
                ctx.line(b"")?;
                break;
            }
            let image = if forward { &file.before } else { &file.after };
            let rules = Rules { whitespace, style: file.whitespace.unwrap_or_default(), ..Rules::default() };
            let (data, blank) = crate::apply::selected_with_rules(image, &hunks, !forward, true, &rules)?
                .map_err(|_| Error::invalid("patch does not apply"))?;
            let mut errors = WhitespaceErrors::default();
            if destination != Destination::Stash {
                let lines = memchr::memchr_iter(b'\n', &header).count() + 2 * usize::from(pieces.mode_selected());
                errors.append(&rules, (b"<stdin>", lines), &hunks, forward, blank, all)?;
            }
            // Combined mode checks both destinations first; only explicit policies diagnose checks.
            if both && explicit {
                let check = if whitespace == Whitespace::Fix { Whitespace::Warn } else { whitespace };
                errors.report(check)?;
                errors.report(check)?;
            }
            if whitespace == Whitespace::Error && errors.count != 0 {
                if !both || worktree_fallback(ctx, &mut input, &paint)? {
                    errors.report(whitespace)?;
                    if !both {
                        eprintln!("error: 'git apply' failed");
                    }
                }
                finish_attempt(ctx)?;
                if quit {
                    break;
                }
                continue;
            }
            let target = if forward { file.new } else { file.old };
            let mode = if target.is_none() && data.is_empty() {
                0
            } else {
                let current = if forward { file.old } else { file.new };
                let selected = if pieces.mode_selected() { target } else { current.or(target) };
                selected.ok_or_else(|| Error::invalid("missing patch mode"))?.mode
            };
            let saved = if destination == Destination::Stash && file.new.is_some() {
                Some(
                    crate::apply::selected(&file.before, &hunks, false, true)?
                        .ok_or_else(|| Error::invalid("stash patch does not apply"))?,
                )
            } else {
                None
            };
            let mut work_only = false;
            let mut index_data = None;
            let mut index_mode = mode;
            let mut fallback = false;
            if let IndexCheck::Different { bytes: index, mode: staged_mode } = file.index {
                // Without the mode pseudo-hunk, each destination retains its own permissions.
                let current = if forward { file.old } else { file.new };
                let warn = || -> Result<()> {
                    if pieces.mode_selected()
                        && let Some(item) = current
                    {
                        mode_warning(path, staged_mode, item.mode)?;
                    }
                    Ok(())
                };
                warn()?;
                let applied =
                    crate::apply::selected_with_rules(&index, &hunks, !forward, true, &rules)?.map(|(bytes, _)| bytes);
                if let Ok(bytes) = &applied
                    && (mode != 0 || bytes.is_empty())
                {
                    warn()?;
                    if !pieces.mode_selected() && file.old.is_some() && file.new.is_some() {
                        index_mode = staged_mode;
                    }
                    if mode != 0 && *bytes != data {
                        index_data = applied.ok();
                    }
                } else {
                    index_failure(path, applied.err())?;
                    fallback = true;
                    // For converted mode patches only the actual output can prove a stat refresh.
                    work_only =
                        mode == 0 || data != index || mode != staged_mode || mode_patch && file.recipe != (None, None);
                }
            } else if matches!(file.index, IndexCheck::Unmerged) {
                let mut err = io::stderr().lock();
                err.write_all(b"error: ")
                    .and_then(|()| err.write_all(path))
                    .and_then(|()| err.write_all(b": does not exist in index\n"))
                    .map_err(output_error)?;
                fallback = true;
                work_only = true;
            }
            if fallback && !worktree_fallback(ctx, &mut input, &paint)? {
                finish_attempt(ctx)?;
                if quit {
                    break;
                }
                continue;
            }
            errors.report(whitespace)?;
            if !work_only && both {
                errors.report(whitespace)?;
            }
            let before = file.stat.zip(if forward { file.old } else { file.new });
            let allow_same = whitespace == Whitespace::Fix && errors.count != 0
                || destination != Destination::Stash
                    && !hunks.is_empty()
                    && file.recipe == (None, None)
                    && data == *image;
            choices.push(Replacement {
                name: file.name,
                before,
                recipe: file.recipe,
                input_eol: file.input_eol,
                unconfigured_filter: file.unconfigured_filter,
                mode,
                mode_patch,
                data,
                saved,
                work_only,
                allow_same,
                index_mode,
                index_data,
            });
            finish_attempt(ctx)?;
        } else if !manual {
            ctx.line(b"")?;
        }
        if quit {
            break;
        }
    }
    Ok(Some(choices))
}
