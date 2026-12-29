//! Preflight the scan before taking index.lock; revalidate the image under it.
//! As in Git builtin/add.c:536, clean filters observe the held lock.
//! Only completed loose objects can remain after a failure before index publication.
use crate::{
    Context, ExitStatus, output_error,
    stage::Snapshot,
    working::{self, Action, Updates},
};
use fori_core::{Error, Format, HashKind, ObjectKind, RepoPath, Result, Sha1, Sha256, hash_object};
use fori_index::{Comparison, StatData};
use fori_work::{Cleaner, FileStat, Untracked, scan};
use std::{
    ffi::{OsStr, OsString},
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
};

#[derive(Default)]
struct Options<'a> {
    update: bool,
    all: bool,
    dry: bool,
    force: bool,
    intent: bool,
    chmod: Option<bool>,
    refresh: bool,
    renormalize: bool,
    paths: Vec<&'a [u8]>,
}

impl Options<'_> {
    fn check_chmod(&self, path: &[u8], status: &mut ExitStatus) {
        if let Some(on) = self.chmod {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "error: cannot chmod {}x '{}'",
                if on { '+' } else { '-' },
                String::from_utf8_lossy(path)
            );
            *status = ExitStatus::Failure;
        }
    }
    fn mode(&self, mode: u32) -> u32 {
        match (self.chmod, mode & 0o170000) {
            (Some(true), 0o100000) => 0o100755,
            (Some(false), 0o100000) => 0o100644,
            _ => mode,
        }
    }
    fn listing(&self) -> Untracked {
        if self.update {
            Untracked::No
        } else if self.force {
            Untracked::Unfiltered
        } else {
            Untracked::All
        }
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut literal = false;
    let mut from_file = None;
    let mut nul = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            path if literal => opts.paths.push(path),
            b"--" => literal = true,
            b"-A" | b"--all" => opts.all = true,
            b"-u" | b"--update" => opts.update = true,
            b"-n" | b"--dry-run" => opts.dry = true,
            b"-N" | b"--intent-to-add" => opts.intent = true,
            b"-f" | b"--force" => opts.force = true,
            b"--refresh" => opts.refresh = true,
            b"--renormalize" => opts.renormalize = true,
            b"--chmod=+x" => opts.chmod = Some(true),
            b"--chmod=-x" => opts.chmod = Some(false),
            b"--pathspec-file-nul" => nul = true,
            b"--pathspec-from-file" => {
                let Some(file) = args.next() else { return Ok(ExitStatus::Usage) };
                from_file = Some(file.as_os_str());
            }
            bytes if bytes.starts_with(b"--pathspec-from-file=") => {
                from_file = bytes.strip_prefix(b"--pathspec-from-file=").map(OsStr::from_bytes);
            }
            option if option.starts_with(b"-") => return Err(Error::unsupported("add option")),
            path => opts.paths.push(path),
        }
    }
    let mut input = Vec::new();
    let mut decoded = Vec::new();
    if let Some(file) = from_file {
        use std::io::{self, Read};
        if !opts.paths.is_empty() {
            return Err(Error::invalid("'--pathspec-from-file' and pathspec arguments cannot be used together"));
        }
        let path = ctx.cwd.join(file);
        let source: Box<dyn Read> = if file == "-" {
            Box::new(io::stdin().lock())
        } else {
            Box::new(fs::File::open(&path).map_err(|e| Error::io("open", &path, e))?)
        };
        const LIMIT: u64 = 64 * 1024 * 1024;
        source.take(LIMIT + 1).read_to_end(&mut input).map_err(|e| Error::io("read", &path, e))?;
        if input.len() as u64 > LIMIT {
            return Err(Error::unsupported("large pathspec file"));
        }
        if !input.is_empty() {
            let paths = if nul {
                input.as_slice()
            } else {
                for raw in input.strip_suffix(b"\n").unwrap_or(&input).split(|&c| c == b'\n') {
                    let path = raw.strip_suffix(b"\r").unwrap_or(raw);
                    let start = decoded.len();
                    crate::update_index::decode(path, false, &mut decoded)?;
                    if decoded.get(start..).is_none_or(|s| s.contains(&0)) {
                        return Err(Error::invalid("NUL in pathspec"));
                    }
                    decoded.push(0);
                }
                decoded.as_slice()
            };
            for path in paths.strip_suffix(&[0]).unwrap_or(paths).split(|&c| c == 0) {
                if path.is_empty() {
                    return Err(Error::invalid("empty pathspec"));
                }
                opts.paths.push(path);
            }
        }
    } else if nul {
        return Err(Error::invalid("--pathspec-file-nul requires --pathspec-from-file"));
    }
    if opts.refresh && (opts.intent || opts.renormalize || opts.chmod.is_some()) {
        return Err(Error::unsupported("combined add --refresh"));
    }
    if opts.update && opts.all {
        return Err(Error::invalid("options '-u' and '-A' cannot be used together"));
    }
    ctx.root()?;
    working::policy(ctx)?;
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, opts),
        Format::Sha256 => apply::<Sha256>(ctx, opts),
    }
}

fn apply<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    if !opts.update && !opts.all && opts.paths.is_empty() {
        if ctx.repo.config.boolean("advice.addemptypathspec", true)? {
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "Nothing specified, nothing added.\nhint: Maybe you wanted to say 'git add .'?\nhint: Disable this message with \"git config set --global advice.addEmptyPathspec false\""
            );
        }
        return Ok(ExitStatus::Success);
    }
    let mut opts = opts;
    opts.update |= opts.refresh || opts.renormalize;
    let specs = opts.paths.iter().map(|path| normalize(&ctx.repo.layout.prefix, path)).collect::<Result<Vec<_>>>()?;
    let root = ctx.root()?;
    let recursive = !opts.update
        && (specs.is_empty()
            || specs.iter().any(|name| {
                name.is_empty() || fs::symlink_metadata(root.join(OsStr::from_bytes(name))).is_ok_and(|m| m.is_dir())
            }));
    // Discover nested repositories before even touching index.lock. No content
    // reads or filters precede the lock, and it protects the exact scanned image.
    let base = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if ctx.repo.config.raw("core.fsmonitor").is_some() {
        crate::effects::index::check_write_config(ctx)?;
    }
    let sparse = base.index.extension(b"sdir").is_some();
    let mut watch = crate::monitor::query(&ctx.repo, &base)?;
    // An ordinary status never proves the absence of ignored files.
    watch.reuse &=
        opts.listing() != Untracked::Unfiltered && opts.chmod.is_none() && !opts.renormalize && !opts.refresh;
    let preview = if (recursive || sparse) && !(watch.reuse && specs.is_empty()) {
        let listing = scan(&ctx.repo, &base.index, opts.listing())?;
        if sparse
            && !opts.update
            && listing.untracked.iter().any(|p| specs.is_empty() || specs.iter().any(|s| matches(s, p)))
        {
            return Err(Error::unsupported("sparse index edit needs expansion"));
        }
        Some(listing)
    } else {
        None
    };
    let (reservation, updates, status) = plan(ctx, &base, &opts, &specs, preview, watch)?;
    let locked = reservation.bind(base)?;
    if !opts.dry && !updates.is_empty() {
        locked.check(ctx, updates)?.publish(ctx)?;
    }
    Ok(status)
}

// Never discover upwards from an unpopulated submodule: its parent's HEAD
// is not a candidate for this gitlink.
fn gitlink<H: HashKind>(ctx: &Context<'_>, path: &[u8]) -> Result<Option<fori_core::Id<H>>> {
    let root = ctx.root()?.join(OsStr::from_bytes(path));
    let git_dir = root.join(".git");
    if !git_dir.try_exists().map_err(|e| Error::io("inspect gitlink", &git_dir, e))? {
        return Ok(None);
    }
    let options =
        fori_repo::DiscoverOptions { git_dir: Some(&git_dir), worktree: Some(&root), overrides: &ctx.overrides };
    let repo = fori_repo::Repository::discover_with(&root, &options)?;
    if repo.layout.format != ctx.repo.layout.format {
        return Err(Error::unsupported("different gitlink object format"));
    }
    Ok(crate::revision::head::<H>(&repo.layout)?.id)
}

pub(super) fn normalize(prefix: &[u8], path: &[u8]) -> Result<Vec<u8>> {
    if path.is_empty()
        || path.starts_with(b"/")
        || path.starts_with(b":")
        || path.iter().any(|b| matches!(b, b'*' | b'?' | b'[' | b'\\'))
    {
        return Err(Error::unsupported("non-literal pathspec"));
    }
    let name = crate::revision::prefix_path(prefix, path)?;
    if !name.is_empty() {
        RepoPath::new(&name)?;
    }
    Ok(name)
}

pub(super) fn matches(spec: &[u8], path: &[u8]) -> bool {
    spec.is_empty() || path == spec || path.strip_prefix(spec).is_some_and(|rest| rest.starts_with(b"/"))
}

fn show(out: &mut dyn std::io::Write, path: &[u8], remove: bool) -> Result<()> {
    out.write_all(if remove { b"remove '" } else { b"add '" })
        .and_then(|()| out.write_all(path))
        .and_then(|()| out.write_all(b"'\n"))
        .map_err(output_error)
}

pub(super) fn tracked<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
) -> Result<(working::LockedIndex<H>, Updates<H>)> {
    selected(ctx, base, &[])
}

pub(super) fn selected<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    specs: &[Vec<u8>],
) -> Result<(working::LockedIndex<H>, Updates<H>)> {
    let watch = crate::monitor::query(&ctx.repo, &base)?;
    let opts = Options { update: true, ..Options::default() };
    let (reservation, updates, status) = plan(ctx, &base, &opts, specs, None, watch)?;
    if status != ExitStatus::Success {
        return Err(Error::invalid("cannot stage selected paths"));
    }
    Ok((reservation.bind(base)?, updates))
}

pub(super) fn update_paths<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    specs: &[Vec<u8>],
    add: bool,
) -> Result<ExitStatus> {
    let mut watch = crate::monitor::query(&ctx.repo, &base)?;
    watch.reuse = false;
    let opts = Options { update: !add, force: add, ..Default::default() };
    let (reservation, mut updates, status) = plan(ctx, &base, &opts, specs, None, watch)?;
    updates.updated_skipworktree = true;
    if !updates.is_empty() {
        reservation.bind(base)?.check(ctx, updates)?.publish(ctx)?;
    }
    Ok(status)
}

fn plan<H: HashKind>(
    ctx: &mut Context<'_>,
    base: &Snapshot<H>,
    opts: &Options<'_>,
    specs: &[Vec<u8>],
    preview: Option<fori_work::Scan>,
    watch: crate::monitor::Observation,
) -> Result<(working::Reservation, Updates<H>, ExitStatus)> {
    if watch.reuse && specs.is_empty() {
        return Ok((working::LockedIndex::reserve(ctx, base)?, Updates::for_image(base), ExitStatus::Success));
    }
    let mut status = ExitStatus::Success;
    let selected = |name: &[u8]| specs.is_empty() || specs.iter().any(|s| matches(s, name));
    let policy = working::policy(ctx)?;
    use fori_work::{Literal, Scan};
    let listing = opts.listing();
    let observation = match specs {
        [name] if preview.is_none() => fori_work::literal(&ctx.repo, &base.index, name, listing)?,
        _ => Literal::Walk,
    };
    let (scan, start, single) = match observation {
        Literal::Walk => (
            match preview {
                Some(scan) => scan,
                None => scan(&ctx.repo, &base.index, listing)?,
            },
            0,
            None,
        ),
        Literal::Tracked { range, stat } => {
            (Scan { tracked: vec![stat; range.len()], ..Default::default() }, range.start, None)
        }
        Literal::Untracked(stat) => (Scan::default(), 0, Some(stat)),
        Literal::Unmatched => (Scan::default(), 0, None),
    };
    let untracked = || scan.untracked.iter().chain(single.and_then(|_| specs.first().map(Vec::as_slice)));
    let mut cursor = base.index.cursor();
    cursor.seek(start)?;
    let mut seen = vec![(false, false); specs.len()];
    if !specs.is_empty() {
        for _ in &scan.tracked {
            let entry = cursor.advance()?.ok_or_else(|| Error::corrupt("scan length"))?;
            for (spec, (normal, skipped)) in specs.iter().zip(&mut seen) {
                if matches(spec, entry.path) {
                    if entry.flags.skip_worktree {
                        *skipped = true;
                    } else {
                        *normal = true;
                    }
                }
            }
        }
    }
    let mut sparse = Vec::new();
    for (spec, (found, skipped)) in specs.iter().zip(seen) {
        if found || untracked().any(|path| matches(spec, path)) {
            continue;
        }
        if skipped {
            sparse.push(spec.as_slice());
            continue;
        }
        if !spec.is_empty() {
            let name = String::from_utf8_lossy(spec);
            if !opts.update
                && let Ok(meta) = fs::symlink_metadata(ctx.root()?.join(OsStr::from_bytes(spec)))
            {
                if meta.is_dir() && !fori_work::ignored_directory(&ctx.repo, spec)? {
                    continue;
                }
                if meta.is_dir() || meta.is_file() || meta.is_symlink() {
                    use std::io::Write;
                    if status == ExitStatus::Success {
                        let _ = writeln!(
                            std::io::stderr(),
                            "The following paths are ignored by one of your .gitignore files:"
                        );
                    }
                    let _ = writeln!(std::io::stderr(), "{name}");
                    status = ExitStatus::Failure;
                    continue;
                }
            }
            return Err(Error::invalid(format!("pathspec '{name}' did not match any files")));
        }
    }
    if !sparse.is_empty() {
        use std::io::Write;
        let mut err = std::io::stderr().lock();
        let _ = writeln!(
            err,
            "The following paths and/or pathspecs matched paths that exist\noutside of your sparse-checkout definition, so will not be\nupdated in the index:"
        );
        for path in sparse {
            let _ = err.write_all(if path.is_empty() { b"." } else { path });
            let _ = err.write_all(b"\n");
        }
        if ctx.repo.config.boolean("advice.updatesparsepath", true)? {
            let _ = writeln!(
                err,
                "hint: If you intend to update such entries, try one of the following:\nhint: * Use the --sparse option.\nhint: * Disable or modify the sparsity rules.\nhint: Disable this message with \"git config set --global advice.updateSparsePath false\""
            );
        }
        status = ExitStatus::Failure;
    }
    let mut links = Vec::new();
    let mut tracked_links = Vec::new();
    let store = ctx.objects::<H>()?;
    let cleaner = Cleaner::with_blobs(&ctx.repo, &base.index, |id, buf| {
        // Renormalization deliberately ignores the previous blob's CRLFs.
        if opts.renormalize {
            return Ok(());
        }
        store.read(id, buf).map(|_| ())
    })?;
    let mut cleaner = if opts.refresh { cleaner } else { cleaner.for_add() };
    let mut preflight = base.index.cursor();
    preflight.seek(start)?;
    for file in &scan.tracked {
        let entry = preflight.advance()?.ok_or_else(|| Error::corrupt("scan length"))?;
        if !selected(entry.path) || entry.flags.skip_worktree || entry.flags.assume_valid {
            continue;
        }
        if opts.intent && entry.stage != 0 {
            return Err(Error::unsupported("intent to add unmerged entry"));
        }
        if let Some(file) = file {
            match file.mode & 0o170000 {
                0o100000 if opts.intent => (),
                0o100000 => cleaner.preflight(entry.path)?,
                0o040000 => {
                    if entry.stage != 0 {
                        return Err(Error::unsupported("unmerged directory replacement"));
                    }
                    if let Some(id) = gitlink::<H>(ctx, entry.path)? {
                        tracked_links.push((entry.path, id));
                    }
                }
                0o120000 => (),
                _ => return Err(Error::unsupported("non-regular worktree entry")),
            }
        }
    }
    for path in untracked().filter(|p| selected(p)) {
        if let Some(name) = path.strip_suffix(b"/") {
            if opts.intent {
                return Err(Error::unsupported("intent to add embedded repository"));
            }
            let file = cleaner
                .stat(name)?
                .filter(|f| f.mode & 0o170000 == 0o040000)
                .ok_or_else(|| Error::invalid("embedded repository changed during add"))?;
            let Some(id) = gitlink(ctx, name)? else {
                use std::io::Write;
                let mut err = std::io::stderr().lock();
                let _ = err.write_all(
                    &[
                        b"error: '".as_slice(),
                        path,
                        b"' does not have a commit checked out\nerror: unable to index file '",
                        path,
                        b"'\n",
                    ]
                    .concat(),
                );
                return Err(Error::invalid("adding files failed"));
            };
            links.push((name, id, file.stat));
        } else if !opts.intent {
            cleaner.preflight(path)?;
        }
    }
    // A partial add also revisits racy survivors outside its pathspec at publication.
    for &slot in base.index.racy() {
        let entry = base.index.entry(slot)?;
        if entry.stage == 0
            && entry.mode & 0o170000 == 0o100000
            && !entry.flags.skip_worktree
            && !entry.flags.assume_valid
            && (!selected(entry.path) || opts.intent)
            && entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds)
            && cleaner.stat(entry.path)?.is_some_and(|s| {
                entry.stat.compare(entry.mode, &s.stat, s.mode, policy, true, false) == Comparison::Clean
            })
        {
            cleaner.preflight(entry.path)?;
        }
    }
    let mut advice = !links.is_empty() && ctx.repo.config.boolean("advice.addembeddedrepo", true)?;
    // Unsupported conversions must not even change the directory timestamp.
    // Reserve only after every selected path passes, before the first clean filter.
    let reservation = working::LockedIndex::reserve(ctx, base)?;
    let mut transaction = store.transaction();
    let mut updates = Updates::for_image(base);
    for (path, id, stat) in links {
        opts.check_chmod(path, &mut status);
        if opts.dry {
            show(ctx.out, path, false)?;
        } else {
            updates.push(path, Action::Stage(0, id, 0o160000, stat, Default::default()));
        }
        use std::io::Write;
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(&[b"warning: adding embedded git repository: ".as_slice(), path, b"\n"].concat());
        if advice {
            advice = false;
            // Git builtin/add.c: check_embedded_repo, advice.c: advise_if_enabled.
            let _ = err.write_all(&[b"hint: You've added another git repository inside your current repository.\nhint: Clones of the outer repository will not contain the contents of\nhint: the embedded repository and will not know how to obtain it.\nhint: If you meant to add a submodule, use:\nhint:\nhint: \tgit submodule add <url> ".as_slice(),path,b"\nhint:\nhint: If you added this path by mistake, you can remove it from the\nhint: index with:\nhint:\nhint: \tgit rm --cached ",path,b"\nhint:\nhint: See \"git help submodule\" for more information.\nhint: Disable this message with \"git config set --global advice.addEmbeddedRepo false\"\n"].concat());
        }
    }
    let mut data = Vec::new();
    let mut cursor = base.index.cursor();
    cursor.seek(start)?;
    let empty_blob = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut previous_conflict = Vec::new();
    let mut tracked_links = tracked_links.into_iter().peekable();
    for actual in &scan.tracked {
        let position = cursor.position();
        let entry = cursor.advance()?.ok_or_else(|| Error::corrupt("scan length"))?;
        if !selected(entry.path) || entry.flags.assume_valid || entry.flags.skip_worktree {
            continue;
        }
        if entry.stage != 0 {
            if previous_conflict == entry.path {
                continue;
            }
            previous_conflict.clear();
            previous_conflict.extend_from_slice(entry.path);
        }
        if let Some(dir) = actual.as_ref().filter(|f| f.mode & 0o170000 == 0o040000) {
            if let Some((_, id)) = tracked_links.next_if(|(path, _)| *path == entry.path) {
                if opts.refresh || opts.renormalize {
                    continue;
                }
                opts.check_chmod(entry.path, &mut status);
                if entry.mode != 0o160000 || id != entry.id {
                    if opts.dry {
                        show(ctx.out, entry.path, false)?;
                    } else {
                        updates.push(entry.path, Action::Stage(0, id, 0o160000, dir.stat, Default::default()));
                    }
                }
                continue;
            }
            // An unpopulated submodule still has its directory, but no local HEAD.
            if entry.mode == 0o160000 {
                continue;
            }
        }
        let Some(file) = actual.as_ref().filter(|f| f.mode & 0o170000 != 0o040000) else {
            if opts.refresh || opts.renormalize {
                continue;
            }
            if opts.dry {
                show(ctx.out, entry.path, true)?;
            } else {
                updates.push(entry.path, Action::Remove);
            }
            continue;
        };
        if opts.intent {
            continue;
        }
        if file.mode & 0o170000 != 0o100000 {
            opts.check_chmod(entry.path, &mut status);
        }
        if entry.stage == 0
            && !opts.renormalize
            && opts.mode(entry.mode) == entry.mode
            && !entry.flags.intent_to_add
            && entry.stat.compare(entry.mode, &file.stat, file.mode, policy, entry.id == empty_blob, false)
                == Comparison::Clean
            && !entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds)
        {
            continue;
        }
        let read = cleaner.read(entry.path, file, &mut data)?;
        let prior = if entry.stage != 0 {
            base.index.cursor().get(entry.path, 2)?.map(|ours| ours.mode)
        } else {
            Some(entry.mode)
        };
        let mode = opts.mode(working::mode(&read.stat, prior, policy)?);
        updates.filter_ran |= read.filter_ran;
        if entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds) {
            updates.compared(base.index.slot(position).ok_or_else(|| Error::corrupt("scan slot"))?);
        }
        let id = if opts.dry || opts.refresh {
            hash_object(ObjectKind::Blob, &data)?
        } else {
            transaction.write(ObjectKind::Blob, &data)?
        };
        if id == entry.id && mode == entry.mode && entry.stage == 0 && !entry.flags.intent_to_add {
            if entry.stat != read.stat.stat {
                updates.push(entry.path, Action::Refresh(read.stat.stat));
            }
        } else if opts.refresh {
            continue;
        } else if opts.dry {
            show(ctx.out, entry.path, false)?;
        } else {
            updates.push(entry.path, Action::Stage(0, id, mode, read.stat.stat, Default::default()));
        }
    }
    for path in untracked().filter(|p| selected(p) && !p.ends_with(b"/")) {
        let file = if let Some(file) = single {
            file
        } else {
            let full = ctx.root()?.join(OsStr::from_bytes(path));
            let meta = fs::symlink_metadata(&full).map_err(|e| Error::io("stat", &full, e))?;
            FileStat { mode: meta.mode(), stat: StatData::from(&meta), nlink: meta.nlink() }
        };
        if file.mode & 0o170000 != 0o100000 {
            opts.check_chmod(path, &mut status);
        }
        if opts.intent {
            if opts.dry {
                show(ctx.out, path, false)?;
            } else {
                let id = transaction.write(ObjectKind::Blob, b"")?;
                let mode = opts.mode(working::mode(&file, None, policy)?);
                let flags = fori_index::Flags { intent_to_add: true, ..Default::default() };
                updates.push(path, Action::Stage(0, id, mode, StatData::default(), flags));
            }
            continue;
        }
        let read = cleaner.read(path, &file, &mut data)?;
        let mode = opts.mode(working::mode(&read.stat, None, policy)?);
        updates.filter_ran |= read.filter_ran;
        if opts.dry {
            show(ctx.out, path, false)?;
        } else {
            let id = transaction.write(ObjectKind::Blob, &data)?;
            let flags = fori_index::Flags { fsmonitor_valid: mode & 0o170000 == 0o100000, ..Default::default() };
            updates.push(path, Action::Stage(0, id, mode, read.stat.stat, flags));
        }
    }
    watch.apply(&ctx.repo, base, &scan, crate::monitor::Pass::Stage { start }, &mut updates)?;
    transaction.commit()?;
    Ok((reservation, updates, status))
}
