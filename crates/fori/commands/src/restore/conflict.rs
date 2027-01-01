//! Recreate selected conflicts without publishing the intermediate unresolve.
use super::*;
use crate::stage::Snapshot;
use fori_diff::text::merge::{Merger, Settings, Style};
use fori_odb::ObjectStore;
use fori_repo::Attribute;

pub(crate) enum Command {
    Restore,
    Checkout,
    Switch,
}

const CONFLICT: &[u8] = b"conflict";
const MERGE: &[u8] = b"merge";
const OURS: &[u8] = b"ours";
const THEIRS: &[u8] = b"theirs";
const IGNORE: &[u8] = b"ignore-unmerged";
const SKIP: &[u8] = b"ignore-skip-worktree-bits";

pub(crate) fn takes_style(flag: &[u8]) -> bool {
    flag.strip_prefix(b"--").is_some_and(|s| !s.is_empty() && CONFLICT.starts_with(s))
}

fn prefix(flag: &[u8]) -> Option<&[u8]> {
    let name = flag.strip_prefix(b"--")?.split(|&b| b == b'=').next()?;
    let name = name.strip_prefix(b"no-").unwrap_or(name);
    (!name.is_empty()).then_some(name)
}

pub(crate) fn merge_option(flag: &[u8]) -> bool {
    prefix(flag).is_some_and(|name| CONFLICT.starts_with(name) || MERGE.starts_with(name))
}

pub(crate) fn path_option(flag: &[u8]) -> bool {
    prefix(flag).is_some_and(|name| [MERGE, CONFLICT, OURS, THEIRS, IGNORE, SKIP].iter().any(|n| n.starts_with(name)))
}

#[derive(Default)]
pub(crate) struct Choice {
    pub stage: u8,
    pub ignore: bool,
    pub ignore_skip: bool,
    pub force: bool,
    pub detach: bool,
    pub style: Option<Style>,
    pub(crate) merge: Option<bool>,
}

impl Choice {
    pub(crate) fn merging(&self) -> bool {
        self.merge.unwrap_or(self.style.is_some())
    }

    pub(super) fn simple(&mut self, flag: &[u8], checkout: bool) -> bool {
        match flag {
            flag if checkout && crate::switch::checkout_option(flag, &mut self.force, &mut self.detach) => (),
            b"2" => self.stage = 2,
            b"3" => self.stage = 3,
            b"m" => self.merge = Some(true),
            _ => return false,
        }
        true
    }

    pub(crate) fn long<'a>(
        &mut self,
        flag: &'a [u8],
        command: Command,
        next: impl FnOnce() -> Option<&'a [u8]>,
    ) -> Result<bool> {
        let raw = flag.strip_prefix(b"--").ok_or_else(|| Error::invalid("expected long option"))?;
        // Count competing options in Git's table order even when handled elsewhere.
        let names: &[&[u8]] = match command {
            Command::Switch => &[b"create", MERGE, CONFLICT],
            Command::Checkout => &[
                MERGE,
                CONFLICT,
                b"overwrite-ignore",
                OURS,
                b"track",
                THEIRS,
                b"ignore-other-worktrees",
                b"inter-hunk-context",
                SKIP,
            ],
            Command::Restore => &[MERGE, CONFLICT, b"overlay", OURS, THEIRS, IGNORE, b"inter-hunk-context", SKIP],
        };
        let Some((name, enabled)) = crate::options::long_option(raw, names)? else { return Ok(false) };
        let value = raw.splitn(2, |&b| b == b'=').nth(1);
        if name == CONFLICT && enabled {
            let Some(value) = value.or_else(next) else {
                eprintln!("error: option `conflict' requires a value");
                return Ok(false);
            };
            if let Some(style) = style(value) {
                self.style = Some(style);
                if self.merge == Some(false) {
                    self.merge = None;
                }
                return Ok(true);
            }
            eprintln!("error: unknown conflict style '{}'", String::from_utf8_lossy(value));
            return Ok(false);
        }
        if !enabled && matches!(name, OURS | THEIRS) {
            eprintln!("error: unknown option `{}'", String::from_utf8_lossy(raw));
            return Ok(false);
        }
        if value.is_some() {
            crate::options::no_value(name, enabled)?;
            return Ok(false);
        }
        match name {
            MERGE => self.merge = Some(enabled),
            CONFLICT => self.style = None,
            OURS => self.stage = 2,
            THEIRS => self.stage = 3,
            IGNORE => self.ignore = enabled,
            SKIP => self.ignore_skip = enabled,
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub(super) fn check(&self, staged: bool, source: bool, patch: bool) -> Result<()> {
        let merge = self.merging();
        let (force, detach) = (self.force, self.detach);
        if u8::from(merge) + u8::from(self.stage != 0) + u8::from(force) > 1 {
            return Err(Error::invalid(
                "git checkout: --ours/--theirs, --force and --merge are incompatible when\nchecking out of the index.",
            ));
        }
        if patch {
            if force || self.ignore || detach {
                let flag = if force {
                    "--force"
                } else if self.ignore {
                    "--ignore-unmerged"
                } else {
                    "--detach"
                };
                return Err(Error::invalid(format!("'{flag}' cannot be used with updating paths")));
            }
            if merge {
                return Err(Error::invalid("options '--merge' and '--patch' cannot be used together"));
            }
        }
        if merge && self.ignore {
            return Err(Error::invalid("options '--ignore-unmerged' and '-m' cannot be used together"));
        }
        if self.stage != 0 || merge {
            if staged {
                return Err(Error::invalid(if merge {
                    "'--merge' or '--conflict' cannot be used with --staged"
                } else {
                    "'--ours' or '--theirs' cannot be used with --staged"
                }));
            }
            if source {
                return Err(Error::invalid(
                    "'--merge', '--ours', or '--theirs' cannot be used when checking out of a tree",
                ));
            }
        }
        Ok(())
    }
}

fn style(value: &[u8]) -> Option<Style> {
    match value {
        b"merge" => Some(Style::Merge),
        b"diff3" => Some(Style::Diff3),
        b"zdiff3" => Some(Style::ZDiff3),
        _ => None,
    }
}

pub(super) fn recreate<H: HashKind>(
    ctx: &Context<'_>,
    opts: &Options<'_>,
    base: Snapshot<H>,
    objects: &ObjectStore<H>,
    head: Option<Id<H>>,
) -> Result<ExitStatus> {
    let config = &ctx.repo.config;
    if opts.recurse
        || config.boolean("merge.renormalize", false)?
        || config.boolean("core.sparsecheckout", false)?
        || base.index.extension(b"sdir").is_some()
    {
        return Err(Error::unsupported("recursive, sparse or renormalized conflict checkout"));
    }
    let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, &opts.paths)?;
    let mut updates = Updates::for_image(&base);
    let mut cursor = base.index.cursor();
    for row in base.index.resolve_undo() {
        let row = row?;
        if !spec.matches(row.path, None)?
            || cursor.get(row.path, 1)?.is_some()
            || cursor.get(row.path, 2)?.is_some()
            || cursor.get(row.path, 3)?.is_some()
        {
            continue;
        }
        if !base.index.directory(row.path).is_empty() {
            return Err(Error::unsupported("resolve-undo directory conflict"));
        }
        if cursor.get(row.path, 0)?.is_some_and(|e| e.flags.skip_worktree) {
            return Err(Error::unsupported("skipped conflict"));
        }
        for (stage, side) in (1..=3).zip(row.stages) {
            if let Some((mode, id)) = side {
                updates.push(row.path, Action::Stage(stage, id, mode, Default::default(), Default::default()));
            }
        }
        updates.consume_undo = true;
    }
    let image = updates.project(ctx, &base)?;
    let source = Leaves::default();
    let Some(mut paths) = select(ctx, opts, &image, &source, objects)? else { return Ok(ExitStatus::Failure) };
    let labels = crate::worktree::read(&ctx.repo.layout.git_dir.join("MERGE_LABELS"))?.unwrap_or_default();
    let mut lines = labels.split(|&c| c == b'\n');
    let (ancestor, ours, theirs) = match (lines.next(), lines.next(), lines.next()) {
        (Some(a), Some(b), Some(c)) => (a, b, c),
        _ => (b"base".as_slice(), b"ours".as_slice(), b"theirs".as_slice()),
    };
    let style = opts
        .style
        .or_else(|| style(config.get("merge.conflictstyle").unwrap_or(b"merge")))
        .ok_or_else(|| Error::invalid("invalid merge conflict style"))?;
    let mut tree = Worktree::open(ctx.root()?, config)?;
    let refreshed = checkout_index::promised(ctx, objects, || {
        let mut ids = Vec::new();
        let mut cursor = image.cursor();
        for state in &paths {
            for stage in 0..=3 {
                if let Some(entry) = cursor.get(state.path.as_bytes(), stage)?
                    && matches!(entry.mode, 0o100644 | 0o100755)
                {
                    ids.push(entry.id);
                }
            }
        }
        Ok(ids)
    })?;
    let objects = refreshed.as_ref().unwrap_or(objects);
    let mut cleaner =
        fori_work::Cleaner::with_blobs(&ctx.repo, &image, checkout_index::blobs(objects, "expected attribute blob"))?;
    let mut cursor = image.cursor();
    let mut merged = Vec::new();
    let mut drivers = Vec::new();
    let mut regular = Vec::new();
    let mut merger = Merger::default();
    let policy = ctx.repo.policies()?.stat;
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut scratch = Vec::new();
    let mut observed = Vec::new();
    let mut missing = Vec::new();
    for state in &mut paths {
        let name = state.path.as_bytes();
        let file = tree.stat(state.path)?;
        state.disk = match file {
            None => {
                missing.push(state.path);
                Disk::Missing
            }
            Some(file) if matches!(file.mode & 0o170000, 0o100000 | 0o120000) => {
                observed.push((state.path, file));
                Disk::Modified
            }
            Some(_) => return Err(Error::unsupported("conflict checkout obstruction")),
        };
        if let Some(entry) = cursor.get(name, 0)? {
            if !matches!(entry.mode, 0o100644 | 0o100755) {
                return Err(Error::unsupported("non-file conflict checkout"));
            }
            if let Some(file) = file
                && entry.stat.compare(entry.mode, &file.stat, file.mode, policy, entry.id == empty, false)
                    == Comparison::Clean
                && !entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds)
            {
                state.disk = Disk::Clean;
                continue;
            }
            crate::merge::read_blob(objects, entry.id, &mut scratch)?;
            updates.push(name, Action::Stage(0, entry.id, entry.mode, entry.stat, entry.flags));
            regular.push(true);
            continue;
        }
        regular.push(false);
        let mut data = [Vec::new(), Vec::new(), Vec::new()];
        for (stage, bytes) in (1..=3).zip(&mut data) {
            let Some(entry) = cursor.get(name, stage)? else {
                if stage == 1 {
                    continue;
                }
                return Err(Error::invalid("missing selected conflict stage"));
            };
            if !matches!(entry.mode, 0o100644 | 0o100755) {
                return Err(Error::unsupported("non-file conflict stages"));
            }
            crate::merge::read_blob(objects, entry.id, bytes)?;
        }
        let attrs = cleaner.checkout_attributes(name)?;
        let mut settings = Settings { base: ancestor, ours, theirs, style, ..Settings::low_level() };
        if let Attribute::Value(v) = attrs.get(b"conflict-marker-size") {
            match revision::number(v).ok().and_then(|n| u16::try_from(n).ok()) {
                Some(n) if n > 0 => settings.marker_size = n,
                Some(_) => (),
                None => {
                    eprintln!("warning: invalid marker-size '{}', expecting an integer", String::from_utf8_lossy(v))
                }
            }
        }
        let driver = match attrs.get(b"merge") {
            Attribute::Set => Some(b"text".as_slice()),
            Attribute::Unset => Some(b"binary".as_slice()),
            Attribute::Unspecified => config.get("merge.default"),
            Attribute::Value(v) => Some(v),
        };
        match driver {
            None | Some(b"text") => (),
            Some(b"binary") => settings.driver = fori_diff::text::merge::Driver::Binary,
            Some(b"union") => settings.favor = fori_diff::text::merge::Favor::Union,
            Some(driver) => {
                let driver = std::str::from_utf8(driver).map_err(|_| Error::unsupported("merge driver name"))?;
                let command = config
                    .get(&format!("merge.{driver}.driver"))
                    .ok_or_else(|| Error::unsupported("unknown merge driver"))?;
                drivers.push((regular.len() - 1, command, data, settings.marker_size));
                continue;
            }
        }
        let [old, left, right] = data;
        let result = merger.merge_file(&old, &left, &right, settings)?;
        let target = state.target.as_mut().ok_or_else(|| Error::invalid("missing merge target"))?;
        target.id = hash_object::<H>(ObjectKind::Blob, &result.data)?;
        merged.push(result.data);
    }
    paths.retain(|state| state.disk != Disk::Clean);
    let Decision::Ready(mut plan) = plan(paths, Mode::Discard)? else {
        return Err(Error::invalid("conflict checkout refused"));
    };
    plan.expect_removals(observed)?;
    crate::effects::index::check_checkout(ctx, &plan)?;
    let mut prepared = checkout_index::prepare_resolved(ctx, objects, &base, None, &plan, true)?;
    if prepared.has_filters() {
        if !drivers.is_empty() {
            return Err(Error::unsupported("combined merge and checkout drivers"));
        }
        // An absent conflicted rules file can supply stage two to Git's attribute lookup.
        let rules = |name: &[u8]| name == b".gitattributes" || name.ends_with(b"/.gitattributes");
        for slot in image.conflicts() {
            if rules(image.path(slot)?) {
                return Err(Error::unsupported("filtered checkout with conflicted attributes"));
            }
        }
        if plan.files.iter().any(|(path, _)| rules(path.as_bytes())) {
            return Err(Error::unsupported("filtered checkout replacing attributes"));
        }
    }
    let lock = LockedIndex::reserve(ctx, &base)?;
    let mut outputs = merged.iter();
    let mut kinds = regular.iter();
    prepared.prefilter(ctx, &base, &plan, |id, data| {
        if kinds.next() == Some(&true) {
            return crate::merge::read_blob(objects, id, data);
        }
        let body = outputs.next().ok_or_else(|| Error::invalid("missing merge output"))?;
        data.extend_from_slice(body);
        Ok(())
    })?;
    let local = can_save_inputs(&plan);
    let guarded = local || plan.removals.is_empty();
    let original = (!drivers.is_empty()).then(|| checkout_index::index_identity(&base));
    let mut cleanup = original.is_none().then(|| prepared.cleanup_paths(&base, &plan, false, None, guarded));
    let mut written = Vec::new();
    let conflicts = regular.iter().filter(|&&file| !file).count();
    let checked = lock.bind(base)?.check(ctx, updates)?;
    let result = checked
        .publish_paths(ctx, || {
            // Run configured drivers only after every path and the index have passed preflight.
            for (slot, command, data, marker_size) in drivers {
                let (path, item) = plan.files.get_mut(slot).ok_or_else(|| Error::invalid("missing merge path"))?;
                let request = fori_diff::merge::DriverInput {
                    path: path.as_bytes(),
                    labels: [ancestor, ours, theirs],
                    data: data.each_ref().map(Vec::as_slice),
                    marker_size,
                    virtual_base: false,
                };
                let result = crate::effects::driver::run(ctx.root()?, command, request)?;
                item.id = hash_object::<H>(ObjectKind::Blob, &result.data)?;
                merged.push(result.data);
            }
            if let Some(original) = original {
                // Drivers can replace the index, and only now are their final output IDs known.
                let current = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
                if checkout_index::index_identity(&current) != original {
                    return Err(Error::invalid("index changed during merge driver"));
                }
                cleanup = Some(prepared.cleanup_paths(&current, &plan, false, None, guarded));
            }
            let mut transaction = objects.transaction();
            for bytes in merged {
                transaction.write(ObjectKind::Blob, &bytes)?;
            }
            transaction.commit()?;
            if !plan.removals.is_empty() {
                tree.verify_absent(&missing)?;
            }
            if local {
                save_inputs(ctx, &mut tree, &plan)?;
            }
            written = checkout_index::materialize(ctx, objects, prepared, &tree, &plan)
                .inspect_err(|_| tree.restore_unopened())?;
            if guarded {
                super::output_check(&plan, &[], false)(&tree, &written)?;
            }
            Ok(plan
                .files
                .iter()
                .zip(written.iter().copied())
                .zip(regular)
                .filter(|(_, refresh)| *refresh)
                .map(|(((path, _), stat), _)| (path.as_bytes().to_vec(), stat))
                .collect())
        })
        .inspect_err(|_| {
            if !written.is_empty()
                && let Some(cleanup) = cleanup
            {
                cleanup(ctx, &tree, &written);
            }
        });
    finish_inputs(&mut tree, true, result)?;
    if opts.count {
        if conflicts != 0 {
            eprintln!("Recreated {conflicts} merge conflict{}", if conflicts == 1 { "" } else { "s" });
        }
        let updated = plan.files.len().saturating_sub(conflicts);
        if conflicts == 0 || updated != 0 {
            eprintln!("Updated {updated} path{} from the index", if updated == 1 { "" } else { "s" });
        }
    }
    crate::switch::post_checkout(ctx, head, head.unwrap_or_else(Id::null), false)
}
