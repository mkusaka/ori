//! Select changes against the exact bytes used to generate each hunk. Do
//! not hold an index lock while waiting for a user or an external editor.
mod manual;
pub(crate) mod paint;
pub(crate) mod pieces;
use super::{Context, ExitStatus, Snapshot, working};
use crate::{apply::space::Style, output_error, revision};
use fori_core::{Error, HashKind, ObjectKind, Result, hash_object};
use fori_diff::text::{Workspace, is_binary};
use fori_work::{Cleaner, Untracked};
use pieces::Pieces;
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
    match plan(ctx, base, specs, mode) {
        Ok(Some(checked)) => checked.publish(ctx)?,
        Ok(None) => (),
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
    if base.index.extension(b"sdir").is_some() {
        return Err(Error::unsupported("patch on sparse index"));
    }
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut paint = paint::Paint::new(ctx)?;
    let style = Style::parse(ctx.repo.config.get("core.whitespace").unwrap_or_default())?;
    let mut unified = configured(ctx)?;
    let manual = if let Mode::Configured(settings) | Mode::Picked(settings) = mode {
        settings.apply(&mut unified);
        settings.manual
    } else {
        false
    };
    // Menu selections are already literal repository-relative names. Only
    // compile user-supplied pathspecs; do not reinterpret a selected filename.
    let patterns = if matches!(mode, Mode::Configured(_)) && !specs.is_empty() {
        use std::os::unix::ffi::OsStrExt;
        let args: Vec<_> = specs.iter().map(|s| std::ffi::OsStr::from_bytes(s).to_owned()).collect();
        let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, &args)?;
        if spec.needs_attributes() {
            return Err(Error::unsupported("attribute patch pathspec"));
        }
        Some(spec)
    } else {
        None
    };
    crate::effects::index::check_write_config(ctx)?;
    let policy = working::policy(ctx)?;
    let store = ctx.objects::<H>()?;
    let minimum = revision::minimum(&ctx.repo.config, &store)?;
    let scan = fori_work::scan(&ctx.repo, &base.index, Untracked::No)?;
    let mut cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, out| store.read(id, out).map(|_| ()))?;
    let mut files = Vec::new();
    for (slot, file) in base.index.slots().zip(&scan.tracked) {
        let e = base.index.entry(slot)?;
        if e.stage != 0
            || e.flags.assume_valid
            || e.flags.skip_worktree
            || match &patterns {
                Some(p) => !p.matches(e.path, None)?,
                None if matches!(mode, Mode::Picked(_)) => {
                    specs.binary_search_by(|p| p.as_slice().cmp(e.path)).is_err()
                }
                None => !specs.is_empty() && !specs.iter().any(|p| super::matches(p, e.path)),
            }
        {
            continue;
        }
        if e.mode == 0o160000 && file.is_some_and(|f| f.mode & 0o170000 == 0o040000) {
            if let Some(tip) = super::gitlink::<H>(ctx, e.path)?
                && tip != e.id
            {
                if mode == Mode::Edit {
                    return Err(Error::unsupported("standalone gitlink editor"));
                }
                files.push((e, file, Some(tip)));
            }
            continue;
        }
        if e.mode & 0o170000 != 0o100000 || file.is_some_and(|f| f.mode & 0o170000 != 0o100000) {
            return Err(Error::unsupported("interactive type change or gitlink"));
        }
        if let Some(f) = file {
            if !e.flags.intent_to_add && unchanged(e, *f, base.timestamp(), policy) {
                continue;
            }
            cleaner.preflight(e.path)?;
        }
        files.push((e, file, None));
    }
    if mode == Mode::Edit && files.len() > 1 {
        return Err(Error::unsupported("multi-file patch editor"));
    }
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
    for (e, file, tip) in files {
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
        if old == new && work_mode == e.mode && !e.flags.intent_to_add {
            continue;
        }
        if old != new && (is_binary(&old) || is_binary(&new)) {
            binary = true;
            continue;
        }
        let id = match tip {
            Some(tip) => tip,
            None => hash_object::<H>(ObjectKind::Blob, &new)?,
        };
        workspace.unified(&old, &new, unified, &mut patch)?;
        let (mut header, a, b) = file_header(e.path, high);
        if file.is_none() {
            writeln!(header, "deleted file mode {:o}", e.mode).map_err(output_error)?;
        }
        if e.flags.intent_to_add {
            writeln!(header, "new file mode {work_mode:o}").map_err(output_error)?;
        }
        if file.is_none() || e.flags.intent_to_add || old != new {
            let old_hex = e.id.hex();
            let new_hex = id.hex();
            let before = revision::abbreviated(&store, e.id, &old_hex, minimum)?;
            let after = revision::abbreviated(&store, id, &new_hex, minimum)?;
            header.extend_from_slice(b"index ");
            if e.flags.intent_to_add {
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
            if file.is_some() && !e.flags.intent_to_add && work_mode == e.mode {
                write!(header, " {:o}", e.mode).map_err(output_error)?;
            }
            header.push(b'\n');
        }
        if !patch.is_empty() {
            patch_labels(&mut header, (!e.flags.intent_to_add).then_some(&a), file.map(|_| b.as_slice()));
        }
        shown = true;
        let mut chosen = Vec::new();
        let mut new_mode = e.mode;
        if mode == Mode::Edit {
            header.extend_from_slice(&patch);
            let edited = crate::config::editor::edit(ctx, "ADD_EDIT.patch", &header)?;
            let start = edited
                .windows(4)
                .position(|s| s == b"\n@@ ")
                .map(|n| n.saturating_add(1))
                .ok_or_else(|| Error::invalid("no patch hunks"))?;
            chosen.extend_from_slice(edited.get(start..).ok_or_else(|| Error::invalid("edited patch"))?);
        } else {
            let change_mode = (file.is_some() && !e.flags.intent_to_add && work_mode != e.mode)
                .then(|| format!("old mode {:o}\nnew mode {work_mode:o}\n", e.mode).into_bytes());
            let prompt = if file.is_none() {
                "Stage deletion"
            } else if e.flags.intent_to_add {
                "Stage addition"
            } else {
                "Stage this hunk"
            };
            let style = style.resolve(cleaner.indexed_attributes(e.path)?.get(b"whitespace"))?;
            paint.set_style(style);
            let mut pieces = Pieces::new(&patch, change_mode, prompt, file.is_some() && !patch.is_empty());
            pieces.decorate(ctx, &paint, &mut header)?;
            if manual {
                retained = retained.saturating_add(header.len()).saturating_add(patch.len());
                if retained > 128 * 1024 * 1024 {
                    return Err(Error::invalid("interactive diff too large"));
                }
                pending.push(manual::Pending {
                    path: e.path,
                    old: (!e.flags.intent_to_add).then_some(e.id),
                    new: id,
                    mode: e.mode,
                    work_mode,
                    stat,
                    style,
                    header,
                    pieces,
                });
                continue;
            }
            ctx.out.write_all(&header).map_err(output_error)?;
            let stage = Stage { path: e.path, header: &header, style };
            quit = pieces.interact(&ctx.repo, ctx.out, &mut input, Edit::<H>::Stage(&old, stage))?;
            if patch.is_empty() && (file.is_none() || e.flags.intent_to_add) {
                ctx.out.write_all(b"\n").map_err(output_error)?;
                if pieces.any_selected() {
                    selected.push(Selection { path: e.path, tip, mode: work_mode, data: Vec::new(), stat });
                }
                continue;
            }
            chosen = pieces.assemble()?;
            stage.whitespace(&ctx.repo.config, &chosen, false)?;
            if pieces.mode_selected() || e.flags.intent_to_add && !chosen.is_empty() {
                new_mode = work_mode;
            }
            if (!chosen.is_empty() || new_mode != e.mode) && matches!(mode, Mode::Configured(_)) {
                crate::stage::needs_merge(ctx.out, &base.index)?;
            }
            ctx.out.write_all(b"\n").map_err(output_error)?;
        }
        if chosen.is_empty() && new_mode == e.mode {
            continue;
        }
        let data = if chosen == patch {
            new.clone()
        } else if chosen.is_empty() {
            old.clone()
        } else {
            crate::apply::selected(&old, &chosen, false, true)?.ok_or_else(|| Error::invalid("patch does not apply"))?
        };
        if file.is_none() && data.is_empty() {
            new_mode = 0;
        }
        // Only the full, unchanged worktree image can vouch for stat data.
        // A partial or edited hunk must remain visible to diff-files.
        let stat = if mode != Mode::Edit && new_mode == work_mode && data == new { stat } else { Default::default() };
        selected.push(Selection { path: e.path, tip, mode: new_mode, data, stat });
    }
    drop(cleaner);
    if !pending.is_empty() {
        selected = manual::choose(ctx, pending, &mut input)?;
    }
    if !shown {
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
    header: &'a [u8],
    style: Style,
}

impl Stage<'_> {
    fn whitespace(self, config: &fori_repo::Config, hunks: &[u8], check: bool) -> Result<()> {
        if hunks.is_empty() {
            return Ok(());
        }
        match config.get("apply.whitespace") {
            Some(b"nowarn") => Ok(()),
            // An implicit check is quiet, but an explicit warning applies to both passes.
            None if check => Ok(()),
            None | Some(b"warn") => crate::restore::patch::warn_whitespace(self.style, self.header, hunks),
            Some(b"fix" | b"strip" | b"error" | b"error-all") => {
                // Do not publish a line that the configured policy would change or reject.
                let mut blank_tail = false;
                for line in hunks.split_inclusive(|&b| b == b'\n') {
                    if let Some(data) = line.strip_prefix(b"+") {
                        if !self.style.describe(data, false).is_empty() {
                            return Err(Error::unsupported("interactive whitespace correction or rejection"));
                        }
                        blank_tail = data.trim_ascii().is_empty();
                    } else if !line.trim_ascii().is_empty() {
                        blank_tail = false;
                    }
                }
                // A later nonblank line rules out a new blank at EOF.
                if self.style.eof() && blank_tail {
                    return Err(Error::unsupported("interactive trailing blank correction or rejection"));
                }
                Ok(())
            }
            Some(_) => Err(Error::invalid("invalid whitespace option")),
        }
    }
}

pub(crate) enum Edit<'a, H: HashKind> {
    Stage(&'a [u8], Stage<'a>),
    Restore(&'a [u8]),
    Checkout(crate::restore::patch::CheckoutEdit<'a>),
    Manual(&'a fori_odb::ObjectStore<H>, Option<fori_core::Id<H>>, &'a mut Vec<u8>, Stage<'a>),
}

fn file_header(path: &[u8], high: bool) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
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
