//! Select changes against the exact bytes used to generate each hunk. Do
//! not hold an index lock while waiting for a user or an external editor.
mod manual;
mod paint;
pub(crate) mod pieces;
use super::{Context, ExitStatus, Snapshot, working};
use crate::{output_error, revision};
use fori_core::{Error, HashKind, ObjectKind, Result, hash_object};
use fori_diff::text::{Workspace, is_binary};
use fori_work::{Cleaner, Untracked};
use pieces::{Pieces, Step};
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

struct Selection<'a> {
    path: &'a [u8],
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
    let paint = paint::Paint::new(ctx)?;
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
                if mode == Mode::Edit || manual {
                    return Err(Error::unsupported("manual gitlink patch"));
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
    let mut links = Vec::new();
    for (e, file, tip) in files {
        if quit {
            break;
        }
        if let Some(tip) = tip {
            // Only the child HEAD is stageable. Never invent a blob for the
            // synthetic 'Subproject commit' lines, or stage a dirty suffix.
            shown = true;
            let (mut header, a, b) = file_header(e.path, high);
            writeln!(header, "index {:.7}..{:.7} 160000", e.id.hex().as_str(), tip.hex().as_str())
                .map_err(output_error)?;
            patch_labels(&mut header, Some(&a), Some(&b));
            ctx.out.write_all(&header).map_err(output_error)?;
            writeln!(ctx.out, "@@ -1 +1 @@\n-Subproject commit {}\n+Subproject commit {tip}", e.id)
                .map_err(output_error)?;
            let decision = answer(ctx.out, &mut input, b"(1/1) Stage this hunk [y,n,q,a,d,?]? ")?;
            ctx.out.write_all(b"\n").map_err(output_error)?;
            if matches!(decision, b'y' | b'a') {
                let stat = file.as_ref().ok_or_else(|| Error::invalid("missing submodule"))?.stat;
                links.push((e.path, tip, stat));
            }
            if decision == b'q' {
                break;
            }
            continue;
        }
        old.clear();
        new.clear();
        patch.clear();
        if !e.flags.intent_to_add {
            store.read(&e.id, &mut old)?;
        }
        let (work_mode, stat) = if let Some(f) = file {
            let read = cleaner.read(e.path, f, &mut new)?;
            (working::mode(&read.stat, Some(e.mode), policy)?, read.stat.stat)
        } else {
            (0, Default::default())
        };
        if old == new && work_mode == e.mode && !e.flags.intent_to_add {
            continue;
        }
        if is_binary(&old) || is_binary(&new) {
            binary = true;
            continue;
        }
        let id = hash_object::<H>(ObjectKind::Blob, &new)?;
        let old_hex = e.id.hex();
        let new_hex = id.hex();
        let before = revision::abbreviated(&store, e.id, &old_hex, minimum)?;
        let after = revision::abbreviated(&store, id, &new_hex, minimum)?;
        workspace.unified(&old, &new, unified, &mut patch)?;
        let (mut header, a, b) = file_header(e.path, high);
        if file.is_none() {
            writeln!(header, "deleted file mode {:o}", e.mode).map_err(output_error)?;
        }
        if e.flags.intent_to_add {
            writeln!(header, "new file mode {work_mode:o}").map_err(output_error)?;
        }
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
        // Empty additions and deletions have no @@ lines, but the file
        // header is still a selectable change. Never infer assent from EOF.
        if !manual && patch.is_empty() && (file.is_none() || e.flags.intent_to_add) && mode != Mode::Edit {
            shown = true;
            ctx.out.write_all(&header).map_err(output_error)?;
            let prompt = if file.is_none() {
                b"(1/1) Stage deletion [y,n,q,a,d,p,P,?]? "
            } else {
                b"(1/1) Stage addition [y,n,q,a,d,p,P,?]? "
            };
            let decision = answer(ctx.out, &mut input, prompt)?;
            ctx.out.write_all(b"\n").map_err(output_error)?;
            if decision == b'q' {
                break;
            }
            if matches!(decision, b'y' | b'a') {
                selected.push(Selection { path: e.path, mode: work_mode, data: Vec::new(), stat });
            }
            continue;
        }
        patch_labels(&mut header, (!e.flags.intent_to_add).then_some(&a), file.map(|_| b.as_slice()));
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
            let mut pieces = Pieces::new(&patch, change_mode, prompt, file.is_some());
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
                    header,
                    pieces,
                });
                continue;
            }
            ctx.out.write_all(&header).map_err(output_error)?;
            quit = pieces.interact(&ctx.repo, ctx.out, &mut input, Edit::<H>::Stage(&old))?;
            chosen = pieces.assemble()?;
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
        selected.push(Selection { path: e.path, mode: new_mode, data, stat });
    }
    drop(cleaner);
    if !pending.is_empty() {
        selected = manual::choose(ctx, pending, &mut input)?;
    }
    if !shown {
        ctx.out
            .write_all(if binary { b"Only binary files changed.\n" } else { b"No changes.\n" })
            .map_err(output_error)?;
    }
    if selected.is_empty() && links.is_empty() {
        return Ok(None);
    }
    for &(path, tip, _) in &links {
        if super::gitlink::<H>(ctx, path)? != Some(tip) {
            return Err(Error::invalid("submodule HEAD changed during selection"));
        }
    }
    let held = working::LockedIndex::reserve(ctx, &base)?;
    let mut tx = store.transaction();
    let mut updates = working::Updates::for_image(&base);
    for (path, tip, stat) in links {
        updates.push(path, working::Action::Stage(0, tip, 0o160000, stat, Default::default()));
    }
    for file in selected {
        let action = if file.mode == 0 {
            working::Action::Remove
        } else {
            let id = tx.write(ObjectKind::Blob, &file.data)?;
            working::Action::Stage(0, id, file.mode, file.stat, Default::default())
        };
        updates.push(file.path, action);
    }
    tx.commit()?;
    held.bind(base)?.check(ctx, updates).map(Some)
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

pub(crate) enum Edit<'a, H: HashKind> {
    Stage(&'a [u8]),
    Restore(&'a [u8]),
    Manual(&'a fori_odb::ObjectStore<H>, Option<fori_core::Id<H>>, &'a mut Vec<u8>),
}

impl Pieces {
    pub(crate) fn interact<H: HashKind>(
        &mut self,
        repo: &fori_repo::Repository,
        out: &mut dyn Write,
        input: &mut impl BufRead,
        mut source: Edit<'_, H>,
    ) -> Result<bool> {
        loop {
            let mut draft = match self.ask(out, input)? {
                Step::Done => return Ok(false),
                Step::Quit => return Ok(true),
                Step::Edit(draft) => draft,
            };
            let retry = !matches!(source, Edit::Restore(_));
            let old: &[u8] = match &mut source {
                Edit::Stage(data) | Edit::Restore(data) => data,
                Edit::Manual(store, id, data) => {
                    data.clear();
                    if let Some(id) = id {
                        store.read(id, data)?;
                    }
                    data
                }
            };
            loop {
                draft = crate::config::editor::edit_in(repo, "addp-hunk-edit.diff", &draft)?;
                if draft.is_empty() || self.edited(old, &draft)? {
                    break;
                }
                if !retry {
                    eprintln!("error: patch does not apply");
                    break;
                }
                let prompt = b"Your edited hunk does not apply. Edit again (saying \"no\" discards!) [y/n]? ";
                if answer(out, input, prompt)? != b'y' {
                    break;
                }
            }
        }
    }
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

// Validate an edit against the selected prefix, never against a new index
// read. An invalid edit must not discard earlier choices or reach publication.
fn edit_hunk(old: &[u8], chosen: &mut Vec<u8>, draft: &[u8]) -> Result<bool> {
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
    if !malformed && draft.starts_with(b"@@ ") && chosen.len() > start {
        match crate::apply::selected(old, chosen, false, true) {
            Ok(Some(_)) => return Ok(true),
            Ok(None) => (),
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => (),
            Err(e) => return Err(e),
        }
    }
    chosen.truncate(start);
    Ok(false)
}

pub(crate) fn answer(out: &mut dyn Write, input: &mut impl BufRead, prompt: &[u8]) -> Result<u8> {
    use std::io::Read;
    let keys = prompt.rsplit(|&b| b == b'[').next().unwrap_or_default();
    let mut line = Vec::new();
    loop {
        out.write_all(prompt).and_then(|()| out.flush()).map_err(output_error)?;
        line.clear();
        if input.take(4097).read_until(b'\n', &mut line).map_err(|e| Error::io("read answer", "stdin", e))? == 0 {
            return Ok(b'q');
        }
        if line.len() > 4096 {
            return Err(Error::invalid("answer too long"));
        }
        if !prompt.contains(&b'[') {
            match line.first().map(u8::to_ascii_lowercase) {
                Some(key @ (b'y' | b'n')) => return Ok(key),
                _ => continue,
            }
        }
        match line.trim_ascii() {
            [one] if b"ynqadepP?".contains(one) && keys.contains(one) => return Ok(*one),
            [one] => writeln!(out, "Unknown command '{}' (use '?' for help)", char::from(*one)),
            [] => continue,
            text => writeln!(out, "Only one letter is expected, got '{}'", String::from_utf8_lossy(text)),
        }
        .map_err(output_error)?;
    }
}
