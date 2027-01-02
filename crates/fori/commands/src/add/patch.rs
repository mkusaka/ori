//! Select changes against the exact bytes used to generate each hunk. Do
//! not hold an index lock while waiting for a user or an external editor.
mod manual;
pub(crate) mod paint;
pub(crate) mod pieces;
mod standalone;
use super::{Context, ExitStatus, Snapshot, working};
use crate::{
    apply::{Whitespace, space::Style},
    output_error, revision,
};
use fori_core::{Error, HashKind, ObjectKind, Result, hash_object};
use fori_diff::text::Workspace;
use fori_work::Untracked;
use pieces::Pieces;
pub(super) use standalone::edit_paths;
use std::io::{self, BufRead, Write};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Mode {
    Menu,
    Picked(Settings),
    Configured(Settings),
    Edit,
}

#[derive(Default, Clone, Copy, PartialEq)]
pub(crate) struct Settings {
    pub(super) context: Option<usize>,
    pub(super) inter_hunk: Option<usize>,
    pub(super) manual: bool,
}
impl Settings {
    pub(crate) fn option(&mut self, flag: &[u8], args: &mut std::slice::Iter<'_, std::ffi::OsString>) -> Result<bool> {
        use std::os::unix::ffi::OsStrExt;
        let (slot, name, inline) = match flag {
            b"-U" | b"--unified" => (&mut self.context, "--unified", None),
            b"--inter-hunk-context" => (&mut self.inter_hunk, "--inter-hunk-context", None),
            _ if flag.starts_with(b"-U") => (&mut self.context, "--unified", flag.strip_prefix(b"-U")),
            _ if flag.starts_with(b"--unified=") => (&mut self.context, "--unified", flag.strip_prefix(b"--unified=")),
            _ if flag.starts_with(b"--inter-hunk-context=") => {
                (&mut self.inter_hunk, "--inter-hunk-context", flag.strip_prefix(b"--inter-hunk-context="))
            }
            _ => return Ok(false),
        };
        let n = inline
            .or_else(|| args.next().map(|s| s.as_bytes()))
            .and_then(|s| std::str::from_utf8(s).ok())
            .and_then(|s| s.parse::<i32>().ok())
            .ok_or_else(|| Error::invalid(format!("'{name}' expects a number")))?;
        *slot = Some(usize::try_from(n).map_err(|_| Error::invalid(format!("'{name}' cannot be negative")))?);
        Ok(true)
    }
    pub(crate) fn check(self, patch: bool) -> Result<()> {
        if !patch && self != Self::default() {
            let flag = if self.manual {
                "--no-auto-advance"
            } else if self.context.is_some() {
                "--unified"
            } else {
                "--inter-hunk-context"
            };
            return Err(Error::invalid(format!("'{flag}' requires '--interactive/--patch'")));
        }
        Ok(())
    }
    pub(crate) fn apply(self, unified: &mut fori_diff::text::Unified<'_>) {
        if let Some(n) = self.context {
            unified.context = n;
        }
        if let Some(n) = self.inter_hunk {
            unified.inter_hunk = n;
        }
    }
}

struct Selection<'a, H: HashKind> {
    path: &'a [u8],
    tip: Option<fori_core::Id<H>>,
    mode: u32,
    data: Vec<u8>,
    stat: fori_index::StatData,
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Whole,
    Remove,
    Create,
}

impl<'a, H: HashKind> Selection<'a, H> {
    // Type changes have two independent answers but only one index slot.
    fn append(self, selected: &mut Vec<Self>, create: bool) -> Result<bool> {
        if create {
            if !selected.last().is_some_and(|prior| prior.path == self.path && prior.mode == 0) {
                let mut err = io::stderr().lock();
                for part in [b"error: ".as_slice(), self.path, b": already exists in index\n"] {
                    err.write_all(part).map_err(output_error)?;
                }
                return Ok(false);
            }
            selected.pop();
        }
        selected.push(self);
        Ok(true)
    }

    fn interactive(self, selected: &mut Vec<Self>, create: bool) -> Result<()> {
        if !self.append(selected, create)? {
            writeln!(io::stderr().lock(), "error: 'git apply' failed").map_err(output_error)?;
        }
        Ok(())
    }
}

// A binary notice carries no data. Only a complete index line can identify a
// deletion or an existing replacement blob, even when the mode was selected.
struct Binary<H: HashKind> {
    full: bool,
    mode: u32,
    id: fori_core::Id<H>,
}

impl<H: HashKind> Binary<H> {
    fn available(&self, store: &fori_odb::ObjectStore<H>) -> Result<bool> {
        Ok(self.full && (self.mode == 0 || store.contains(&self.id)?))
    }

    fn data(&self, store: &fori_odb::ObjectStore<H>) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        if self.mode != 0
            && (store.read(&self.id, &mut data)? != ObjectKind::Blob
                || hash_object::<H>(ObjectKind::Blob, &data)? != self.id)
        {
            return Err(Error::invalid("invalid binary patch object"));
        }
        Ok(data)
    }

    fn select<'a>(
        self,
        store: &fori_odb::ObjectStore<H>,
        path: &'a [u8],
        stat: fori_index::StatData,
    ) -> Result<Option<Selection<'a, H>>> {
        if self.available(store)? {
            let data = self.data(store)?;
            // The verified blob matches the worktree image captured before the prompt.
            return Ok(Some(Selection { path, mode: self.mode, tip: None, data, stat }));
        }
        if !self.full {
            short_binary_error(path, true)?;
            return Ok(None);
        }
        let mut err = io::stderr().lock();
        for part in [
            b"error: missing binary patch data for '".as_slice(),
            path,
            b"'\nerror: binary patch does not apply to '",
            path,
            b"'\n",
        ] {
            err.write_all(part).map_err(output_error)?;
        }
        binary_failure(&mut err, path, true)?;
        Ok(None)
    }
}

pub(crate) fn short_binary_error(path: &[u8], apply: bool) -> Result<()> {
    let mut err = io::stderr().lock();
    for part in [b"error: cannot apply binary patch to '".as_slice(), path, b"' without full index line\n"] {
        err.write_all(part).map_err(output_error)?;
    }
    binary_failure(&mut err, path, apply)
}

fn binary_failure(err: &mut impl Write, path: &[u8], apply: bool) -> Result<()> {
    let suffix: &[u8] =
        if apply { b": patch does not apply\nerror: 'git apply' failed\n" } else { b": patch does not apply\n" };
    for part in [b"error: ".as_slice(), path, suffix] {
        err.write_all(part).map_err(output_error)?;
    }
    Ok(())
}

pub(crate) fn check_standalone(args: &[std::ffi::OsString]) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let mut args = args.iter();
    let Some(flag) = args.next() else { return Ok(()) };
    if args.as_slice().iter().take_while(|s| *s != "--").any(|s| s == "-p" || s == "--patch") {
        return Ok(());
    }
    let mut settings = Settings::default();
    if flag == "--no-auto-advance" {
        settings.manual = true;
    } else {
        settings.option(flag.as_bytes(), &mut args)?;
    }
    settings.check(false)
}

pub(crate) fn configured(ctx: &Context<'_>) -> Result<fori_diff::text::Unified<'static>> {
    if ctx.repo.config.integer("diff.context", 3)? < 0 {
        return Err(Error::invalid("diff.context cannot be negative"));
    }
    crate::diff_tree::options::configured_patch(&ctx.repo.config)
}

pub(super) fn select<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    specs: &[Vec<u8>],
    mode: Mode,
) -> Result<ExitStatus> {
    if matches!(mode, Mode::Configured(settings) if !settings.manual) {
        crate::stage::needs_merge(ctx.out, &base.index)?;
    }
    let mut draft = None;
    let result = plan_with_draft(ctx, base, specs, mode, &mut draft)
        .and_then(|checked| checked.map_or(Ok(()), |checked| checked.publish(ctx)));
    if let Some(draft) = draft
        && let Err(error) = draft.finish(ctx, result.is_ok())
    {
        eprintln!("error: could not save ADD_EDIT.patch: {error}");
    }
    match result {
        Ok(()) => (),
        Err(e) if matches!(e.reason(),fori_core::Reason::Invalid(s) if s=="unknown diff algorithm") => {
            eprintln!(
                "error: option diff-algorithm accepts \"myers\", \"minimal\", \"patience\" and \"histogram\"\nerror: could not parse diff"
            );
            return Ok(ExitStatus::Failure);
        }
        Err(e) => return Err(e),
    }
    Ok(ExitStatus::Success)
}

pub(crate) fn plan<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    specs: &[Vec<u8>],
    mode: Mode,
) -> Result<Option<working::CheckedIndex<H>>> {
    plan_with_draft(ctx, base, specs, mode, &mut None)
}

pub(super) fn pathspec(ctx: &Context<'_>, args: &[std::ffi::OsString]) -> Result<fori_repo::Pathspec> {
    let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, args)?;
    if spec.needs_attributes()
        && (ctx.repo.config.boolean("core.sparsecheckout", false)?
            || std::env::var_os("GIT_ATTR_SOURCE").is_some()
            || ctx.repo.config.raw("attr.tree").is_some())
    {
        return Err(Error::unsupported("attribute patch pathspec with sparse or alternate rules"));
    }
    Ok(spec)
}

fn plan_with_draft<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    specs: &[Vec<u8>],
    mode: Mode,
    draft: &mut Option<standalone::Draft>,
) -> Result<Option<working::CheckedIndex<H>>> {
    if base.index.extension(b"sdir").is_some() {
        return Err(Error::unsupported("patch on sparse index"));
    }
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut paint = paint::Paint::new(ctx)?;
    let style = Style::parse(ctx.repo.config.get("core.whitespace").unwrap_or_default())?;
    let mut unified = configured(ctx)?;
    // Classify once below, including explicit text attributes on blobs with NUL bytes.
    unified.force_text = true;
    if mode == Mode::Edit {
        unified.context = 7;
    }
    let manual = if let Mode::Configured(settings) | Mode::Picked(settings) = mode {
        settings.apply(&mut unified);
        settings.manual
    } else {
        false
    };
    // Menu selections are already literal repository-relative names. Only
    // compile user-supplied pathspecs; do not reinterpret a selected filename.
    let patterns = if matches!(mode, Mode::Configured(_) | Mode::Edit) && !specs.is_empty() {
        use std::os::unix::ffi::OsStrExt;
        let args: Vec<_> = specs.iter().map(|s| std::ffi::OsStr::from_bytes(s).to_owned()).collect();
        Some(pathspec(ctx, &args)?)
    } else {
        None
    };
    crate::effects::index::check_write_config(ctx)?;
    let policy = working::policy(ctx)?;
    let store = ctx.objects::<H>()?;
    let minimum = revision::minimum(&ctx.repo.config, &store)?;
    let scan = fori_work::scan(&ctx.repo, &base.index, Untracked::No)?;
    let mut attrs = crate::check_attr::PathAttributes::new(&ctx.repo, &ctx.overrides, &base.index, |id, out| {
        store.read(id, out).map(|_| ())
    })?;
    let check_link = super::link_guard(ctx)?;
    let mut files = Vec::new();
    for (slot, file) in base.index.slots().zip(&scan.tracked) {
        let e = base.index.entry(slot)?;
        if (e.stage != 0 && mode != Mode::Edit)
            || e.flags.assume_valid
            || e.flags.skip_worktree
            || match &patterns {
                Some(p) => !attrs.matches(p, e.path, e.mode == 0o160000)?,
                None if matches!(mode, Mode::Picked(_)) => {
                    specs.binary_search_by(|p| p.as_slice().cmp(e.path)).is_err()
                }
                None => false,
            }
        {
            continue;
        }
        if e.stage != 0 {
            return Err(Error::unsupported("standalone patch on unmerged path"));
        }
        if e.mode == 0o160000 && file.is_some_and(|f| f.mode & 0o170000 == 0o040000) {
            if let Some(tip) = super::gitlink::<H>(ctx, e.path)?
                && tip != e.id
            {
                if mode == Mode::Edit {
                    return Err(Error::unsupported("standalone gitlink editor"));
                }
                files.push((e, file, Some(tip), Part::Whole));
            }
            continue;
        }
        let kind = e.mode & 0o170000;
        if !matches!(kind, 0o100000 | 0o120000) {
            return Err(Error::unsupported("interactive type change or gitlink"));
        }
        if let Some(f) = file {
            let work_mode = working::mode(f, Some(e.mode), policy)?;
            if !e.flags.intent_to_add && unchanged(e, *f, base.timestamp(), policy) {
                continue;
            }
            if work_mode == 0o120000 {
                check_link(e.path)?;
            }
            if f.mode & 0o170000 == 0o100000 {
                attrs.cleaner.preflight(e.path)?;
            }
            // Patch selection hides an intent entry; the standalone editor compares
            // against its empty blob and must still see both halves of a type change.
            if e.flags.intent_to_add && mode != Mode::Edit {
                files.push((fori_index::Entry { mode: work_mode, ..e }, file, None, Part::Whole));
                continue;
            }
            if work_mode & 0o170000 != kind {
                files.push((e, &None, None, Part::Remove));
                // Like an intent addition, the second section starts with an empty image.
                let mut new = e;
                new.flags.intent_to_add = true;
                new.mode = work_mode;
                files.push((new, file, None, Part::Create));
                continue;
            }
        }
        files.push((e, file, None, Part::Whole));
    }
    let mut cleaner = attrs.cleaner;
    let mut batch = standalone::Batch::new();
    working::preflight_racy(&base, &mut cleaner)?;
    let mut workspace = Workspace::default();
    let (mut old, mut new, mut patch) = (Vec::new(), Vec::new(), Vec::new());
    let mut selected = Vec::new();
    let mut pending = Vec::new();
    let mut retained = 0usize;
    let mut input = io::stdin().lock();
    let mut shown = false;
    let mut binary = false;
    let mut quit = false;
    for (e, file, tip, part) in files {
        if quit {
            break;
        }
        old.clear();
        new.clear();
        patch.clear();
        let (work_mode, stat) = if let Some(tip) = tip {
            old = gitlink_line(e.id);
            new = gitlink_line(tip);
            (e.mode, Default::default())
        } else {
            if !e.flags.intent_to_add {
                store.read(&e.id, &mut old)?;
            }
            if let Some(f) = file {
                let read = cleaner.read(e.path, f, &mut new)?;
                (working::mode(&read.stat, Some(e.mode), policy)?, read.stat.stat)
            } else {
                (0, Default::default())
            }
        };
        let create = part == Part::Create;
        let addition = create || file.is_some() && e.flags.intent_to_add && mode != Mode::Edit;
        if old == new && work_mode == e.mode && !addition {
            continue;
        }
        let rules = cleaner.indexed_attributes(e.path)?;
        let diff = diff_attribute(e.mode, work_mode, rules.get(b"diff"));
        let is_binary = old != new && crate::restore::patch::binary_change(ctx, diff, &old, &new)?;
        let mode_change = file.is_some() && !addition && work_mode != e.mode;
        if is_binary && mode != Mode::Edit && file.is_some() && !mode_change {
            binary = true;
            if manual {
                pending.push(None);
            }
            continue;
        }
        let style = style.resolve(rules.get(b"whitespace"))?;
        let style = if e.mode == 0o120000 { style.symlink() } else { style };
        let id = match tip {
            Some(tip) => tip,
            None => hash_object::<H>(ObjectKind::Blob, &new)?,
        };
        if !is_binary {
            workspace.unified(&old, &new, unified, &mut patch)?;
        }
        let (mut header, a, b) = file_header(e.path, high);
        let change_mode = mode_change.then(|| format!("old mode {:o}\nnew mode {work_mode:o}\n", e.mode).into_bytes());
        if mode == Mode::Edit
            && let Some(lines) = &change_mode
        {
            header.extend_from_slice(lines);
        }
        if file.is_none() {
            writeln!(header, "deleted file mode {:o}", e.mode).map_err(output_error)?;
        }
        if addition {
            writeln!(header, "new file mode {work_mode:o}").map_err(output_error)?;
        }
        let mut notice = None;
        if file.is_none() || addition || old != new {
            let old_hex = e.id.hex();
            let new_hex = id.hex();
            let before = revision::abbreviated(&store, e.id, &old_hex, minimum)?;
            let after = revision::abbreviated(&store, id, &new_hex, minimum)?;
            header.extend_from_slice(b"index ");
            if addition {
                header.extend(std::iter::repeat_n(b'0', before.len()));
            } else {
                header.extend_from_slice(before);
            }
            header.extend_from_slice(b"..");
            if file.is_none() {
                header.extend(std::iter::repeat_n(b'0', after.len()));
            } else {
                header.extend_from_slice(after);
            }
            if file.is_some() && !addition && work_mode == e.mode {
                write!(header, " {:o}", e.mode).map_err(output_error)?;
            }
            header.push(b'\n');
            if is_binary {
                let source = if addition { b"/dev/null".as_slice() } else { &a };
                let target = if file.is_none() { b"/dev/null".as_slice() } else { &b };
                for part in [b"Binary files ".as_slice(), source, b" and ", target, b" differ\n"] {
                    header.extend_from_slice(part);
                }
                notice = Some(Binary {
                    full: before == old_hex.as_bytes() && after == new_hex.as_bytes(),
                    mode: work_mode,
                    id,
                });
            }
        }
        if !patch.is_empty() {
            patch_labels(&mut header, (!addition).then_some(&a), file.map(|_| b.as_slice()));
        }
        shown = true;
        let mut new_mode = e.mode;
        if mode == Mode::Edit {
            let change = if let Some(notice) = notice {
                if !notice.available(&store)? {
                    return Err(Error::unsupported("binary patch editor"));
                }
                standalone::Change::Binary(notice)
            } else {
                standalone::Change::Text(change_mode.as_ref().map_or(0, Vec::len))
            };
            batch.push(e, work_mode, style, &header, &patch, change)?;
            continue;
        }
        let data = {
            let prompt = if file.is_none() {
                "Stage deletion"
            } else if addition {
                "Stage addition"
            } else {
                "Stage this hunk"
            };
            let stage = Stage::new(&ctx.repo.config, e.path, &header, style)?;
            paint.set_style(style);
            let mut pieces = Pieces::new(&patch, change_mode, prompt, file.is_some() && !patch.is_empty());
            pieces.decorate(ctx, &paint, &mut header)?;
            if manual {
                retained = retained.saturating_add(header.len()).saturating_add(patch.len());
                if retained > 128 * 1024 * 1024 {
                    return Err(Error::invalid("interactive diff too large"));
                }
                pending.push(Some(manual::Pending {
                    create,
                    notice,
                    stage,
                    old: (!e.flags.intent_to_add).then_some(e.id),
                    new: id,
                    mode: e.mode,
                    work_mode,
                    stat,
                    header,
                    pieces,
                }));
                continue;
            }
            ctx.out.write_all(&header).map_err(output_error)?;
            quit = pieces.interact(&ctx.repo, ctx.out, &mut input, Edit::<H>::Stage(&old, stage))?;
            if let Some(binary) = notice {
                ctx.out.write_all(b"\n").map_err(output_error)?;
                if pieces.any_selected() {
                    selected.extend(binary.select(&store, e.path, stat)?);
                }
                continue;
            }
            if patch.is_empty() && (file.is_none() || e.flags.intent_to_add) {
                ctx.out.write_all(b"\n").map_err(output_error)?;
                if pieces.any_selected() {
                    Selection { path: e.path, tip, mode: work_mode, data: Vec::new(), stat }
                        .interactive(&mut selected, create)?;
                }
                continue;
            }
            let chosen = pieces.assemble()?;
            if pieces.mode_selected() || e.flags.intent_to_add && !chosen.is_empty() {
                new_mode = work_mode;
            }
            if (!chosen.is_empty() || new_mode != e.mode) && matches!(mode, Mode::Configured(_)) {
                crate::stage::needs_merge(ctx.out, &base.index)?;
            }
            ctx.out.write_all(b"\n").map_err(output_error)?;
            if chosen.is_empty() && new_mode == e.mode {
                continue;
            }
            let full = (chosen == patch).then_some(new.as_slice());
            let Some(bytes) = stage.apply(&old, &chosen, Target::Stage(&pieces), full)? else { continue };
            bytes
        };
        if file.is_none() && data.is_empty() {
            new_mode = 0;
        }
        // Only the full, unchanged worktree image can vouch for stat data.
        // A partial or edited hunk must remain visible to diff-files.
        let stat = if new_mode == work_mode && data == new { stat } else { Default::default() };
        Selection { path: e.path, tip, mode: new_mode, data, stat }.interactive(&mut selected, create)?;
    }
    drop(cleaner);
    if !pending.is_empty() {
        selected = manual::choose(ctx, pending, &mut input)?;
    }
    if mode == Mode::Edit {
        selected = batch.apply(ctx, &store, draft)?;
    } else if !shown {
        paint.error(ctx.out, &[if binary { b"Only binary files changed." } else { b"No changes." }])?;
    }
    if selected.is_empty() {
        return Ok(None);
    }
    // An edited synthetic hunk cannot nominate a different commit or become a blob.
    for file in &selected {
        if let Some(tip) = file.tip {
            if file.data != gitlink_line(tip) {
                return Err(Error::invalid("edited submodule patch does not match the selected HEAD"));
            }
            if super::gitlink::<H>(ctx, file.path)? != Some(tip) {
                return Err(Error::invalid("submodule HEAD changed during selection"));
            }
        }
    }
    let held = working::LockedIndex::reserve(ctx, &base)?;
    let mut tx = store.transaction();
    let mut updates = working::Updates::for_image(&base);
    let mut links = Vec::new();
    for file in selected {
        let action = if let Some(tip) = file.tip {
            links.push((file.path.to_vec(), tip));
            // Applying a gitlink hunk does not refresh the directory's stat data.
            working::Action::Stage(0, tip, 0o160000, Default::default(), Default::default())
        } else if file.mode == 0 {
            working::Action::Remove
        } else {
            let id = tx.write(ObjectKind::Blob, &file.data)?;
            working::Action::Stage(0, id, file.mode, file.stat, Default::default())
        };
        updates.push(file.path, action);
    }
    tx.commit()?;
    let checked = held.bind(base)?.check(ctx, updates)?;
    for (path, tip) in links {
        if super::gitlink::<H>(ctx, &path)? != Some(tip) {
            return Err(Error::invalid("submodule HEAD changed during selection"));
        }
    }
    Ok(Some(checked))
}

// Git selects path-specific diff drivers only for regular files.
pub(super) fn diff_attribute(before: u32, after: u32, diff: fori_repo::Attribute<'_>) -> fori_repo::Attribute<'_> {
    if [before, after].iter().any(|mode| mode & 0o170000 == 0o100000) {
        diff
    } else {
        fori_repo::Attribute::Unspecified
    }
}

fn gitlink_line<H: HashKind>(id: fori_core::Id<H>) -> Vec<u8> {
    format!("Subproject commit {id}\n").into_bytes()
}

pub(crate) fn unchanged<H: HashKind>(
    entry: fori_index::Entry<'_, H>,
    file: fori_work::FileStat,
    stamp: fori_index::Timestamp,
    policy: fori_index::StatOptions,
) -> bool {
    entry.stat.compare(entry.mode, &file.stat, file.mode, policy, false, false) == fori_index::Comparison::Clean
        && !entry.stat.is_racy(entry.mode, stamp, policy.nanoseconds)
}

#[derive(Clone, Copy)]
pub(crate) struct Stage<'a> {
    path: &'a [u8],
    header_lines: usize,
    style: Style,
    policy: Option<Whitespace>,
    all: bool,
}

enum Target<'a> {
    Stage(&'a Pieces),
    Check(&'a Pieces),
    File(&'a [u8], &'a mut crate::restore::patch::WhitespaceErrors),
}

impl<'a> Stage<'a> {
    fn new(config: &fori_repo::Config, path: &'a [u8], header: &[u8], style: Style) -> Result<Self> {
        let option = config.get("apply.whitespace");
        let policy = option.map(crate::apply::whitespace).transpose()?;
        let header_lines = memchr::memchr_iter(b'\n', header).count();
        Ok(Self { path, header_lines, style, policy, all: option == Some(b"error-all") })
    }

    fn apply(self, old: &[u8], hunks: &[u8], target: Target<'_>, full: Option<&[u8]>) -> Result<Option<Vec<u8>>> {
        use crate::apply::{Rules, selected_with_rules};
        use crate::restore::patch::WhitespaceErrors;
        if hunks.is_empty() {
            return Ok(Some(old.to_vec()));
        }
        let check = matches!(target, Target::Check(_));
        let policy = self.policy.unwrap_or(if check { Whitespace::Ignore } else { Whitespace::Warn });
        let mut rules = Rules { whitespace: policy, style: self.style, zero: full.is_some(), ..Rules::default() };
        // Keep the full-image shortcut unless correction or an EOF check needs the applied range.
        let (bytes, blank) = if let Some(image) = full
            && policy != Whitespace::Fix
            && (policy == Whitespace::Ignore
                || !self.style.eof()
                || image.split_inclusive(|&b| b == b'\n').next_back().is_none_or(|line| !line.trim_ascii().is_empty()))
        {
            (image.to_vec(), false)
        } else {
            match selected_with_rules(old, hunks, false, true, &rules)? {
                Ok(image) => image,
                Err(position) if matches!(target, Target::File(..)) => {
                    crate::restore::patch::index_failure(self.path, Some(position))?;
                    return Ok(None);
                }
                Err(_) if check => return Ok(None),
                Err(_) => return Err(Error::invalid("patch does not apply")),
            }
        };
        // --check diagnoses EOF even when an earlier line would stop a real write.
        if check && policy == Whitespace::Error {
            rules.whitespace = Whitespace::Warn;
        }
        // The old/new mode lines are part of the applied patch only if selected.
        let pieces = match target {
            Target::Stage(pieces) | Target::Check(pieces) => pieces,
            Target::File(source, errors) => {
                errors.append(&rules, (source, self.header_lines), hunks, true, blank, self.all)?;
                return Ok(Some(bytes));
            }
        };
        let lines = self.header_lines + if pieces.mode_selected() { 2 } else { 0 };
        let mut errors = WhitespaceErrors::default();
        errors.append(&rules, (b"<stdin>", lines), hunks, true, blank, self.all)?;
        errors.report(if check && policy == Whitespace::Fix { Whitespace::Warn } else { policy })?;
        if policy == Whitespace::Error && errors.count != 0 {
            let cached = if check { " --cached" } else { "" };
            writeln!(io::stderr().lock(), "error: 'git apply{cached}' failed").map_err(output_error)?;
            return Ok(None);
        }
        Ok(Some(bytes))
    }
}

pub(crate) enum Edit<'a, H: HashKind> {
    Stage(&'a [u8], Stage<'a>),
    Restore(&'a [u8]),
    Checkout(crate::restore::patch::CheckoutEdit<'a>),
    Manual(&'a fori_odb::ObjectStore<H>, Option<fori_core::Id<H>>, &'a mut Vec<u8>, Stage<'a>),
}

pub(crate) fn file_header(path: &[u8], high: bool) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let [a, b] = [b"a/", b"b/"].map(|prefix| patch_name(prefix, path, high));
    ([b"diff --git ".as_slice(), &a, b" ", &b, b"\n"].concat(), a, b)
}

pub(crate) fn patch_name(prefix: &[u8], path: &[u8], high: bool) -> Vec<u8> {
    let mut name = Vec::new();
    fori_diff::quote_path(&mut name, &[prefix, path].concat(), high);
    name
}

pub(crate) fn patch_labels(header: &mut Vec<u8>, from: Option<&[u8]>, to: Option<&[u8]>) {
    for (marker, name) in [(b"--- ", from), (b"+++ ", to)] {
        header.extend_from_slice(marker);
        let label = name.unwrap_or(b"/dev/null");
        header.extend_from_slice(label);
        // Even quoted names containing a space get a timestamp separator.
        if label.contains(&b' ') {
            header.push(b'\t');
        }
        header.push(b'\n');
    }
}

pub(crate) fn prepare_hunk(chosen: &mut Vec<u8>, draft: &[u8]) -> bool {
    let start = chosen.len();
    // Like git apply, stop the body at trailing non-diff text. Do not
    // silently drop changes following an invalid line inside a hunk.
    let mut trailing = false;
    let mut malformed = false;
    for line in draft.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"@@ ") || matches!(line.first(), Some(b'+' | b'-' | b' ' | b'\n' | b'\\')) {
            if trailing {
                malformed = true;
                break;
            }
            chosen.extend_from_slice(line);
        } else {
            trailing = true;
        }
    }
    !malformed && draft.starts_with(b"@@ ") && chosen.len() > start
}

// Validate an edit against the selected prefix, never against a new index
// read. An invalid edit must not discard earlier choices or reach publication.
fn edit_hunk(old: &[u8], chosen: &mut Vec<u8>, draft: &[u8], path: Option<&[u8]>) -> Result<bool> {
    let start = chosen.len();
    if prepare_hunk(chosen, draft) {
        match crate::apply::selected_with_position(old, chosen, false, true) {
            Ok(Ok(_)) => return Ok(true),
            Ok(Err(line)) => {
                if let Some(path) = path {
                    crate::restore::patch::index_failure(path, Some(line))?;
                    writeln!(io::stderr().lock(), "error: 'git apply --cached' failed").map_err(output_error)?;
                }
            }
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => (),
            Err(e) => return Err(e),
        }
    }
    chosen.truncate(start);
    Ok(false)
}

pub(crate) fn answer(out: &mut dyn Write, input: &mut impl BufRead, prompt: &[u8]) -> Result<u8> {
    loop {
        out.write_all(prompt).map_err(output_error)?;
        let Some(line) = pieces::read(out, input)? else { return Ok(b'q') };
        if let Some(key @ (b'y' | b'n')) = line.first().map(u8::to_ascii_lowercase) {
            return Ok(key);
        }
    }
}
