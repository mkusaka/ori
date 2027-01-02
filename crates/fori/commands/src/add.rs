//! Preflight the scan before taking index.lock; revalidate the image under it.
//! As in Git builtin/add.c:536, clean filters observe the held lock.
//! Only completed loose objects can remain after a failure before index publication.
mod directories;
mod path_file;
pub(crate) use path_file::PathFile;
pub(super) mod interactive;
pub(super) mod patch;
mod sparse;
use crate::{
    Context, ExitStatus,
    colour::Advice,
    options::{Argument, Flags, long_option},
    output_error,
    stage::Snapshot,
    working::{self, Action, Updates},
};
use fori_core::{Error, Format, HashKind, ObjectKind, RepoPath, Result, Sha1, Sha256, hash_object};
use fori_index::{Comparison, StatData};
use fori_work::{Cleaner, FileStat, Untracked};
use std::{
    ffi::{OsStr, OsString},
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
};

fn stage_large<H: HashKind, F: FnMut(&fori_core::Id<H>, &mut Vec<u8>) -> Result<()>>(
    opts: &Options<'_>,
    cleaner: &mut Cleaner<'_, H, F>,
    transaction: &mut fori_odb::Transaction<'_, H>,
    path: &[u8],
    file: &FileStat,
) -> Result<Option<(fori_work::Cleaned, fori_core::Id<H>)>> {
    if opts.resolved || opts.renormalize {
        return Ok(None);
    }
    if opts.dry || opts.refresh || opts.info_only {
        cleaner.hash_large_raw(path, file, false)
    } else {
        cleaner.stage_large_raw(path, file, |input, size| transaction.write_blob_stream(size, input))
    }
}

pub(super) type Chmods = std::collections::BTreeMap<Vec<u8>, Option<bool>>;
/// A checked index refresh already planned, with the lock it holds.
pub(super) type Refreshed<H> = (working::Reservation, Updates<H>);
pub(super) type IndexReview<'a, H> = &'a mut dyn FnMut(&Context<'_>, &Snapshot<H>, &mut Updates<H>) -> Result<()>;

#[derive(Default)]
struct Options<'a> {
    update: bool,
    resolved: bool,
    picked: bool,
    update_index: bool,
    info_only: bool,
    sparse: bool,
    rules: Option<crate::sparse_checkout::Rules>,
    all: bool,
    ignore_removal: bool,
    dry: bool,
    force: bool,
    intent: bool,
    chmod: Option<bool>,
    chmod_each: Option<&'a Chmods>,
    refresh: bool,
    renormalize: bool,
    no_warn_embedded: bool,
    verbose: bool,
    ignore_errors: bool,
    ignore_missing: bool,
    paths: Vec<&'a [u8]>,
    removed: &'a [Vec<u8>],
    patterns: Option<Patterns>,
    pattern_ignored: Vec<Vec<u8>>,
}

enum Patterns {
    Paths(fori_repo::Pathspec),
    Observed(Vec<bool>),
}

impl Options<'_> {
    fn chmod_at(&self, path: &[u8]) -> Option<bool> {
        self.chmod_each.and_then(|choices| choices.get(path)).copied().unwrap_or(self.chmod)
    }
    fn check_chmod(&self, path: &[u8], status: &mut ExitStatus) {
        if let Some(on) = self.chmod_at(path) {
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
    fn mode(&self, path: &[u8], mode: u32) -> u32 {
        match (self.chmod_at(path), mode & 0o170000) {
            (Some(true), 0o100000) => 0o100755,
            (Some(false), 0o100000) => 0o100644,
            _ => mode,
        }
    }
    fn listing(&self) -> Untracked {
        if !self.removed.is_empty() {
            Untracked::Unfiltered
        } else if self.update {
            Untracked::No
        } else if self.force {
            Untracked::Unfiltered
        } else {
            Untracked::All
        }
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options {
        ignore_errors: ctx
            .repo
            .config
            .boolean("add.ignoreerrors", ctx.repo.config.boolean("add.ignore-errors", false)?)?,
        ..Default::default()
    };
    // Context options are not negatable. Keep the remaining names in Git's
    // option-table order so ambiguous prefixes report the same candidates.
    const NAMES: &[&[u8]] = &[
        b"dry-run",
        b"verbose",
        b"interactive",
        b"patch",
        b"auto-advance",
        b"unified",
        b"inter-hunk-context",
        b"edit",
        b"force",
        b"update",
        b"renormalize",
        b"resolved",
        b"intent-to-add",
        b"all",
        b"ignore-removal",
        b"refresh",
        b"ignore-errors",
        b"ignore-missing",
        b"sparse",
        b"chmod",
        b"warn-embedded-repo",
        b"pathspec-from-file",
        b"pathspec-file-nul",
    ];
    let (mut menu, mut patch, mut edit, mut resolved) = (false, false, false, false);
    let (mut context, mut inter_hunk) = (-1, -1);
    let mut settings = patch::Settings::default();
    let mut file = PathFile::default();
    let mut chmod = None;
    let mut negatable = None;
    let mut args = Flags::with_dash_operand(args);
    loop {
        if args.path_typo(NAMES) {
            return Ok(ExitStatus::Usage);
        }
        let Some(arg) = args.next_with_end_of_options() else { break };
        let (flag, positive, inline) = match arg {
            Argument::Operand(path) => {
                opts.paths.push(path.as_bytes());
                continue;
            }
            Argument::Flag(b"h" | b"--help" | b"--help-all") => return crate::help::usage(ctx.out, b"add"),
            Argument::Flag([b'-', b'-', long @ ..]) => {
                let names = if long.starts_with(b"no-") || matches!(long, b"n" | b"no") {
                    negatable
                        .get_or_insert_with(|| {
                            NAMES
                                .iter()
                                .copied()
                                .filter(|n| !matches!(*n, b"unified" | b"inter-hunk-context"))
                                .collect::<Vec<_>>()
                        })
                        .as_slice()
                } else {
                    NAMES
                };
                let Some((name, positive)) = long_option(long, names)? else { return crate::help::usage_error(b"add") };
                (name, positive, long.splitn(2, |&b| b == b'=').nth(1))
            }
            Argument::Flag(short) => (short, true, None),
        };
        let label = || {
            let name = String::from_utf8_lossy(flag);
            if flag.len() == 1 {
                format!("switch `{name}'")
            } else if positive {
                format!("option `{name}'")
            } else {
                format!("option `no-{name}'")
            }
        };
        match flag {
            b"U" | b"unified" | b"inter-hunk-context" | b"chmod" | b"pathspec-from-file" if positive => {
                let Some(value) = inline.or_else(|| args.value()) else {
                    eprintln!("error: {} requires a value", label());
                    return Ok(ExitStatus::Usage);
                };
                if flag == b"chmod" {
                    chmod = Some(value);
                } else if flag == b"pathspec-from-file" {
                    file.source(ctx, value)?;
                } else if let Some(n) = fori_repo::config_integer(value).ok().and_then(|n| i32::try_from(n).ok()) {
                    if flag == b"inter-hunk-context" { inter_hunk = n } else { context = n }
                } else {
                    let expected = if value.is_empty() {
                        "a numerical value"
                    } else {
                        "an integer value with an optional k/m/g suffix"
                    };
                    eprintln!("error: {} expects {expected}", label());
                    return Ok(ExitStatus::Usage);
                }
            }
            _ if inline.is_some() => {
                eprintln!("error: {} takes no value", label());
                return Ok(ExitStatus::Usage);
            }
            b"A" | b"all" | b"ignore-removal" => {
                opts.all = positive != (flag == b"ignore-removal");
                opts.ignore_removal = !opts.all;
            }
            b"u" | b"update" => opts.update = positive,
            b"n" | b"dry-run" => opts.dry = positive,
            b"v" | b"verbose" => opts.verbose = positive,
            b"i" | b"interactive" => menu = positive,
            b"p" | b"patch" => patch = positive,
            b"auto-advance" => settings.manual = !positive,
            b"e" | b"edit" => edit = positive,
            b"N" | b"intent-to-add" => opts.intent = positive,
            b"f" | b"force" => opts.force = positive,
            b"refresh" => opts.refresh = positive,
            b"sparse" => opts.sparse = positive,
            b"warn-embedded-repo" => opts.no_warn_embedded = !positive,
            b"ignore-errors" => opts.ignore_errors = positive,
            b"ignore-missing" => opts.ignore_missing = positive,
            b"renormalize" => opts.renormalize = positive,
            b"resolved" => resolved = positive,
            b"chmod" => chmod = None,
            // Negating the filename switch does not discard an earlier source.
            b"pathspec-from-file" => (),
            b"pathspec-file-nul" => file.nul = positive,
            _ => {
                eprintln!("error: unknown {}", label());
                return crate::help::usage_error(b"add");
            }
        }
    }
    for (name, value) in [("--unified", context), ("--inter-hunk-context", inter_hunk)] {
        if value < -1 {
            return Err(Error::invalid(format!("'{name}' cannot be negative")));
        }
    }
    settings.context = usize::try_from(context).ok();
    settings.inter_hunk = usize::try_from(inter_hunk).ok();
    let mode = patch
        .then_some(patch::Mode::Configured(settings))
        .or(menu.then_some(patch::Mode::Menu))
        .or(edit.then_some(patch::Mode::Edit));
    if (patch || menu) && opts.dry {
        return Err(Error::invalid("options '--dry-run' and '--interactive/--patch' cannot be used together"));
    }
    if !patch && !menu {
        for (name, set) in [
            ("--unified", context != -1),
            ("--inter-hunk-context", inter_hunk != -1),
            ("--no-auto-advance", settings.manual),
        ] {
            if set {
                return Err(Error::invalid(format!("the option '{name}' requires '--interactive/--patch'")));
            }
        }
    }
    if mode.is_none() {
        let conflict = match (opts.update, opts.all, resolved) {
            (true, true, true) => Some("'-u/--update', '-A/--all', and '--resolved'"),
            (true, true, _) => Some("'-u/--update' and '-A/--all'"),
            (true, _, true) => Some("'-u/--update' and '--resolved'"),
            (_, true, true) => Some("'-A/--all' and '--resolved'"),
            _ => None,
        };
        if let Some(pair) = conflict {
            return Err(Error::invalid(format!("options {pair} cannot be used together")));
        }
        if opts.ignore_missing && !opts.dry {
            return Err(Error::invalid("the option '--ignore-missing' requires '--dry-run'"));
        }
    }
    if resolved {
        if mode.is_some()
            || opts.intent
            || opts.refresh
            || opts.renormalize
            || chmod.is_some()
            || opts.sparse
            || ctx.repo.config.boolean("core.sparsecheckout", false)?
            || std::env::var_os("GIT_ATTR_SOURCE").is_some()
            || ctx.repo.config.raw("attr.tree").is_some()
        {
            return Err(Error::unsupported("combined or sparse conflict-only staging"));
        }
        opts.resolved = true;
        opts.update = true;
    }
    opts.chmod = match chmod {
        Some([sign @ (b'+' | b'-'), b'x']) => Some(*sign == b'+'),
        Some(value) => {
            return Err(Error::invalid(format!(
                "--chmod param '{}' must be either -x or +x",
                String::from_utf8_lossy(value)
            )));
        }
        None => None,
    };
    if !opts.sparse {
        opts.rules = crate::sparse_checkout::Rules::open(ctx)?;
    }
    if let Some(mode) = mode {
        if file.file.is_some() {
            let other = if mode == patch::Mode::Edit { "--edit" } else { "--interactive/--patch" };
            return Err(Error::invalid(format!(
                "options '--pathspec-from-file' and '{other}' cannot be used together"
            )));
        }
        if opts.sparse || opts.rules.is_some() {
            return Err(Error::unsupported("interactive sparse staging"));
        }
        if opts.dry
            || opts.intent
            || opts.chmod.is_some()
            || opts.update
            || opts.all
            || opts.ignore_removal
            || opts.refresh
            || opts.renormalize
            || file.nul
            || opts.ignore_missing
            || opts.force
            || opts.verbose
        {
            return Err(Error::unsupported("combined patch staging"));
        }
        ctx.root()?;
        if mode == patch::Mode::Menu {
            let paths: Vec<_> = opts.paths.iter().map(|p| OsStr::from_bytes(p).to_owned()).collect();
            return match ctx.repo.layout.format {
                Format::Sha1 => interactive::run::<Sha1>(ctx, &paths, settings),
                Format::Sha256 => interactive::run::<Sha256>(ctx, &paths, settings),
            };
        }
        let paths = if mode == patch::Mode::Edit { patch::edit_paths(ctx, &opts.paths)? } else { &opts.paths };
        let specs = paths.iter().map(|path| path.to_vec()).collect::<Vec<_>>();
        return match ctx.repo.layout.format {
            Format::Sha1 => patch::select(ctx, Snapshot::<Sha1>::read(&ctx.repo.layout.index_file)?, &specs, mode),
            Format::Sha256 => patch::select(ctx, Snapshot::<Sha256>::read(&ctx.repo.layout.index_file)?, &specs, mode),
        };
    }
    let (mut input, mut decoded) = (Vec::new(), Vec::new());
    file.append(ctx, &mut input, &mut decoded, &mut opts.paths)?;
    if opts.refresh && (opts.intent || opts.renormalize || opts.chmod.is_some()) {
        return Err(Error::unsupported("combined add --refresh"));
    }
    ctx.root()?;
    working::policy(ctx)?;
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, opts),
        Format::Sha256 => apply::<Sha256>(ctx, opts),
    }
}

const EMPTY_PATHSPEC: &str =
    "empty string is not a valid pathspec. please use . instead if you meant to match all paths";

pub(super) fn file_paths<'a>(
    ctx: &Context<'_>,
    from_file: Option<&OsStr>,
    nul: bool,
    input: &'a mut Vec<u8>,
    decoded: &'a mut Vec<u8>,
    specs: &mut Vec<&'a [u8]>,
) -> Result<()> {
    if let Some(file) = from_file {
        use std::io::{self, Read};
        if !specs.is_empty() {
            return Err(Error::invalid("'--pathspec-from-file' and pathspec arguments cannot be used together"));
        }
        let path = ctx.cwd.join(file);
        let source: Box<dyn Read> = if file == "-" {
            Box::new(io::stdin().lock())
        } else {
            Box::new(fs::File::open(&path).map_err(|e| Error::io("open", &path, e))?)
        };
        const LIMIT: u64 = 64 * 1024 * 1024;
        source.take(LIMIT + 1).read_to_end(input).map_err(|e| Error::io("read", &path, e))?;
        if input.len() as u64 > LIMIT {
            return Err(Error::refused("--pathspec-from-file larger than 64 MiB"));
        }
        if !input.is_empty() {
            let paths = if nul {
                input.as_slice()
            } else {
                for raw in input.strip_suffix(b"\n").unwrap_or(input).split(|&c| c == b'\n') {
                    let path = raw.strip_suffix(b"\r").unwrap_or(raw);
                    let start = decoded.len();
                    crate::update_index::decode(path, false, decoded).map_err(|_| {
                        Error::invalid(format!("line is badly quoted: {}", String::from_utf8_lossy(path)))
                    })?;
                    if decoded.get(start..).is_none_or(|s| s.contains(&0)) {
                        return Err(Error::invalid("NUL in pathspec"));
                    }
                    decoded.push(0);
                }
                decoded.as_slice()
            };
            for path in paths.strip_suffix(&[0]).unwrap_or(paths).split(|&c| c == 0) {
                if path.is_empty() {
                    return Err(Error::invalid(EMPTY_PATHSPEC));
                }
                specs.push(path);
            }
        }
    } else if nul {
        return Err(Error::invalid("the option '--pathspec-file-nul' requires '--pathspec-from-file'"));
    }
    Ok(())
}

// A gitlink owns its whole subtree even when deinit leaves an ordinary
// directory behind. Check index prefixes before scanning or running filters.
pub(super) fn guard_gitlinks<H: HashKind>(base: &Snapshot<H>, path: &[u8], argument: Option<&[u8]>) -> Result<()> {
    let path = path.strip_suffix(b"/").unwrap_or(path);
    let mut cursor = base.index.cursor();
    let stages = if base.index.conflicts().len() == 0 { 0 } else { 3 };
    for end in path
        .iter()
        .enumerate()
        .filter_map(|(i, &b)| (b == b'/').then_some(i))
        .chain(argument.is_none().then_some(path.len()))
    {
        if end == 0 {
            continue;
        }
        let (parent, _) = path.split_at(end);
        for stage in 0..=stages {
            if cursor.get(parent, stage)?.is_some_and(|entry| entry.mode == 0o160000) {
                let name = String::from_utf8_lossy(parent);
                return Err(Error::invalid(match argument {
                    Some(arg) => format!("Pathspec '{}' is in submodule '{name}'", String::from_utf8_lossy(arg)),
                    None => format!("in unpopulated submodule '{name}'"),
                }));
            }
        }
    }
    Ok(())
}

fn has_markers(data: &[u8], attrs: &fori_repo::Resolved<'_>) -> bool {
    let width = match attrs.get(b"conflict-marker-size") {
        fori_repo::Attribute::Value(value) => std::str::from_utf8(value)
            .ok()
            .and_then(|s| s.trim_ascii_start().parse::<i32>().ok())
            .filter(|&n| n > 0)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(7),
        _ => 7,
    };
    for line in data.split_inclusive(|&b| b == b'\n') {
        // Unlike diff --check, the outer markers require a literal space.
        if let Some((&ch, _)) = line.split_first()
            && let Some((&next, prefix)) = line.get(..=width).and_then(<[u8]>::split_last)
            && match ch {
                b'<' | b'>' => next == b' ',
                b'=' | b'|' => matches!(next, b' ' | b'\t' | b'\n' | b'\r'),
                _ => false,
            }
            && prefix.iter().all(|&b| b == ch)
        {
            return true;
        }
        if fori_diff::text::is_binary(line) {
            break;
        }
    }
    false
}

fn apply<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    if !opts.update && !opts.all && opts.paths.is_empty() {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "Nothing specified, nothing added.");
        if let Some(advice) = Advice::new(ctx, "advice.addEmptyPathspec", true)? {
            let _ = advice.write(&mut std::io::stderr().lock(), b"Maybe you wanted to say 'git add .'?");
        }
        return Ok(ExitStatus::Success);
    }
    let mut opts = opts;
    opts.update |= opts.refresh || opts.renormalize;
    let root = ctx.root()?;
    let patterns =
        opts.paths.iter().any(|p| p.starts_with(b":") || p.iter().any(|b| matches!(b, b'*' | b'?' | b'[' | b'\\')))
            || (!opts.paths.is_empty() && ctx.repo.config.pathspec_defaults.icase()?);
    let sparse::Selection { base, recollapse, advise } = sparse::select::<H>(ctx, &mut opts, patterns)?;
    guard_gitlinks(&base, &ctx.repo.layout.prefix, None)?;
    if patterns {
        return patterned(ctx, opts, base, recollapse.as_ref(), advise);
    }
    let mut specs = Vec::with_capacity(opts.paths.len());
    for &path in &opts.paths {
        if path.is_empty() {
            return Err(Error::invalid(EMPTY_PATHSPEC));
        }
        if path.starts_with(b"/") {
            let root = root.as_os_str().as_bytes();
            let Some(prefix) = path.get(..root.len()) else { return Err(Error::invalid("path outside repository")) };
            if prefix != root
                && !(ctx.repo.config.boolean("core.ignorecase", false)? && prefix.eq_ignore_ascii_case(root))
            {
                return Err(Error::invalid("path outside repository"));
            }
            let tail = path.get(root.len()..).ok_or_else(|| Error::invalid("absolute path"))?;
            if tail.is_empty() || tail == b"/" {
                specs.push(Vec::new());
            } else {
                specs.push(normalize(
                    b"",
                    tail.strip_prefix(b"/").ok_or_else(|| Error::invalid("path outside repository"))?,
                )?);
            }
        } else {
            specs.push(normalize(&ctx.repo.layout.prefix, path)?);
        }
    }
    for (path, original) in specs.iter().zip(&opts.paths) {
        guard_gitlinks(&base, path, Some(original))?;
    }
    // Reject a busy index before a full scan, without changing its directory
    // timestamp before conversion preflight. Absence is not a reservation.
    if specs.is_empty()
        && let Some(locked) = fori_core::Lock::index_lock_conflict(&ctx.repo.layout.index_file)
    {
        working::check_write_config(ctx)?;
        ctx.storage()?;
        return Err(locked);
    }
    if ctx.repo.config.raw("core.fsmonitor").is_some() {
        crate::effects::index::check_write_config(ctx)?;
    }
    let mut watch = crate::monitor::query(&ctx.repo, &base)?;
    // An ordinary status never proves the absence of ignored files.
    watch.reuse &=
        opts.listing() != Untracked::Unfiltered && opts.chmod.is_none() && !opts.renormalize && !opts.refresh;
    let (reservation, updates, status) = plan(ctx, &base, &opts, &specs, None, watch, None, None, None)?;
    let locked = reservation.bind(base)?;
    if !opts.dry && !updates.is_empty() {
        let mut checked = locked.check(ctx, updates)?;
        if let Some(rules) = recollapse {
            checked.recollapse(ctx, &rules)?;
        }
        checked.publish(ctx)?;
    }
    if advise {
        crate::sparse_checkout::expansion_advice(ctx);
    }
    Ok(status)
}

// Check each positive argument against the same scan that will be staged.
// Never expand a wildcard to another recursive pathspec: that would include
// excluded descendants, or an untracked replacement of a deleted directory.
fn patterned<H: HashKind>(
    ctx: &mut Context<'_>,
    mut opts: Options<'_>,
    base: Snapshot<H>,
    recollapse: Option<&crate::sparse_checkout::Rules>,
    advise: bool,
) -> Result<ExitStatus> {
    if opts.ignore_missing || base.index.extension(b"sdir").is_some() || opts.paths.iter().any(|p| p.starts_with(b"/"))
    {
        return Err(Error::unsupported("sparse or mixed absolute add pathspec"));
    }
    let args: Vec<_> = opts.paths.iter().map(|p| OsStr::from_bytes(p).to_owned()).collect();
    let prefix = &ctx.repo.layout.prefix;
    let parsed = ctx.repo.config.pathspec(prefix, &args)?;
    for (path, original) in parsed.patterns().zip(&opts.paths) {
        guard_gitlinks(&base, path, Some(original))?;
    }
    let mut source = if parsed.needs_attributes() {
        if !opts.update && (opts.intent || opts.chmod.is_some())
            || opts.refresh
            || opts.renormalize
            || std::env::var_os("GIT_ATTR_SOURCE").is_some()
            || ctx.repo.config.raw("attr.tree").is_some()
        {
            return Err(Error::unsupported("attribute pathspec outside ordinary add"));
        }
        let store = ctx.objects::<H>()?;
        Some(crate::check_attr::PathAttributes::new(&ctx.repo, &ctx.overrides, &base.index, move |id, buf| {
            crate::merge::read_blob(&store, *id, buf)
        })?)
    } else {
        None
    };
    // One decision per index slot followed by one per scanned name. Filters
    // can rewrite .gitattributes between preflight and staging.
    let mut selected = Vec::new();
    let ordered = parsed.has_icase_exact();
    let mut tracked_seen = vec![None; if ordered { args.len() } else { 0 }];
    let mut other_seen = tracked_seen.clone();
    let bound = fori_work::ScanPlan::paths(&ctx.repo, &base.index, &parsed)?;
    let scope = bound.scope().with_leading_directory(parsed.leading_directory());
    let listing = fori_work::scan_scoped(&ctx.repo, &base.index, opts.listing(), scope)?;
    let mut found = parsed.exclusions();
    let mut skipped = vec![false; args.len()];
    let mut sparse_paths = std::collections::BTreeSet::new();
    let tracked = base.index.slots().map(|slot| {
        let entry = base.index.entry(slot)?;
        Ok::<_, Error>((entry.path, entry.flags.skip_worktree, entry.mode == 0o160000))
    });
    let others = listing.untracked.iter().map(|name| Ok((name, false, false)));
    let mut missing = 0;
    for (slot, candidate) in tracked.chain(others).enumerate() {
        if !ordered && source.is_none() && opts.rules.is_none() {
            while found.get(missing) == Some(&true) {
                missing += 1;
            }
            if missing == found.len() {
                break;
            }
        }
        let (name, skip, directory) = candidate?;
        let outside = skip || opts.rules.as_ref().is_some_and(|r| !r.includes(name));
        let attrs = if let Some(source) = &mut source {
            if slot >= base.index.len() && !source.reachable(&parsed, name)? {
                selected.push(false);
                continue;
            }
            Some(source.resolve_entry(&parsed, name, directory)?)
        } else {
            None
        };
        parsed.mark_matches_entry(name, directory, attrs.as_ref(), if outside { &mut skipped } else { &mut found })?;
        if outside && slot >= base.index.len() && parsed.matches(name, attrs.as_ref())? {
            sparse_paths.insert(name.to_vec());
        }
        if ordered {
            let tracked = slot < base.index.len();
            let visible = tracked
                || !name.ends_with(b"/")
                || parsed
                    .directory_match(name, attrs.as_ref())?
                    .is_some_and(|kind| kind != fori_repo::PathMatch::Leading);
            selected.push(
                !outside
                    && visible
                    && parsed.match_index(
                        name,
                        directory,
                        attrs.as_ref(),
                        if tracked { &mut tracked_seen } else { &mut other_seen },
                    )?,
            );
        } else if attrs.is_some() {
            selected.push(parsed.matches_entry(name, directory, attrs.as_ref())?);
        }
    }
    let mut unmatched = Vec::new();
    for (i, ((arg, &found), skipped)) in args.iter().zip(&found).zip(skipped).enumerate() {
        if found {
            continue;
        }
        if skipped {
            sparse_paths.insert(arg.as_bytes().to_vec());
            continue;
        }
        if let Some(path) = parsed.add_fallback(i) {
            let name = path.strip_suffix(b"/").unwrap_or(path);
            let file = if name.is_empty() { None } else { crate::cleaner(&ctx.repo, &base.index)?.stat(name)? };
            let directory = file.is_some_and(|f| f.mode & 0o170000 == 0o040000);
            if name.is_empty() || directory || file.is_some() && !path.ends_with(b"/") {
                if opts.update && !opts.resolved && !opts.ignore_errors {
                    unmatched.push(arg);
                }
                continue;
            }
        }
        return Err(Error::invalid(format!("pathspec '{}' did not match any files", arg.to_string_lossy())));
    }
    if !unmatched.is_empty() {
        // add -u reports exclusions too when no positive argument matched.
        if found == parsed.exclusions() {
            unmatched = args.iter().collect();
        }
        for arg in unmatched {
            crate::work_path::unmatched(arg)?;
        }
        return Ok(ExitStatus::Fatal);
    }
    if !opts.update && !opts.force {
        let fold = ctx.repo.config.boolean("core.ignorecase", false)?;
        let mut indexed_folded = None;
        for prefix in parsed.fixed_prefixes() {
            let name = prefix.strip_suffix(b"/").unwrap_or(prefix);
            if RepoPath::new(name).is_err() {
                continue;
            }
            let Some(file) = crate::cleaner(&ctx.repo, &base.index)?.stat(name)? else { continue };
            let directory = file.mode & 0o170000 == 0o040000;
            if prefix.ends_with(b"/") && !directory {
                continue;
            }
            if let Some(ignored) = ignored_path(ctx, &base, name, directory)? {
                if ignored == name && !directory {
                    if base.index.cursor().get(name, 0)?.is_some() {
                        continue;
                    }
                    if fold {
                        if indexed_folded.is_none() {
                            indexed_folded = Some(
                                base.index
                                    .slots()
                                    .map(|slot| base.index.path(slot).map(<[u8]>::to_ascii_lowercase))
                                    .collect::<Result<std::collections::HashSet<_>>>()?,
                            );
                        }
                        if indexed_folded.as_ref().is_some_and(|paths| paths.contains(&name.to_ascii_lowercase())) {
                            continue;
                        }
                    }
                }
                if let Some(source) = &mut source
                    && !source.reachable(&parsed, ignored)?
                {
                    continue;
                }
                opts.pattern_ignored.push(ignored.to_vec());
            }
        }
        opts.pattern_ignored.sort_unstable();
        opts.pattern_ignored.dedup();
    }
    opts.patterns =
        Some(if ordered || source.is_some() { Patterns::Observed(selected) } else { Patterns::Paths(parsed) });
    crate::effects::index::check_write_config(ctx)?;
    let mut watch = crate::monitor::query(&ctx.repo, &base)?;
    watch.reuse = false;
    let (reservation, updates, status) = plan(ctx, &base, &opts, &[], Some(listing), watch, None, None, None)?;
    if !opts.dry && !updates.is_empty() {
        let mut checked = reservation.bind(base)?.check(ctx, updates)?;
        if let Some(rules) = recollapse {
            checked.recollapse(ctx, rules)?;
        }
        checked.publish(ctx)?;
    }
    if advise {
        crate::sparse_checkout::expansion_advice(ctx);
    }
    if !sparse_paths.is_empty() {
        let names: Vec<_> = sparse_paths.into_iter().collect();
        crate::sparse_checkout::rejected(ctx, &names.join(&b'\n'))?;
        return Ok(ExitStatus::Failure);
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
    let repo = fori_repo::Repository::discover_child(&root, &ctx.overrides)?;
    if repo.layout.format != ctx.repo.layout.format {
        return Err(Error::invalid("cannot add a submodule of a different hash algorithm"));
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
    let mut name = crate::revision::prefix_path(prefix, path)?;
    if !name.is_empty() {
        RepoPath::new(&name)?;
        if fori_repo::directory_operand(path) {
            name.push(b'/');
        }
    }
    Ok(name)
}

pub(super) use fori_repo::matches_literal as matches;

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
    selected(ctx, base, &[], &[])
}

pub(super) fn selected<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    specs: &[Vec<u8>],
    removed: &[Vec<u8>],
) -> Result<(working::LockedIndex<H>, Updates<H>)> {
    selected_with_blobs(ctx, base, specs, removed, None)
}

pub(super) fn selected_with_blobs<H: HashKind>(
    ctx: &mut Context<'_>,
    base: Snapshot<H>,
    specs: &[Vec<u8>],
    removed: &[Vec<u8>],
    blobs: Option<&mut crate::commit::summary::Bodies<H>>,
) -> Result<(working::LockedIndex<H>, Updates<H>)> {
    let mut watch = crate::monitor::query(&ctx.repo, &base)?;
    watch.reuse &= removed.is_empty();
    let opts = Options { update: true, removed, ..Options::default() };
    let (reservation, updates, status) = plan(ctx, &base, &opts, specs, None, watch, blobs, None, None)?;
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
    skip_removals: &[Vec<u8>],
    (chmod, info_only, chmod_each): (Option<bool>, bool, Option<&Chmods>),
    (refresh, review): (Option<Refreshed<H>>, Option<IndexReview<'_, H>>),
) -> Result<ExitStatus> {
    let mut watch = crate::monitor::query(&ctx.repo, &base)?;
    watch.reuse = false;
    let opts = Options {
        update: !add,
        update_index: true,
        info_only,
        no_warn_embedded: true,
        force: add,
        chmod,
        chmod_each,
        ..Default::default()
    };
    let (held, refresh) = refresh.map_or((None, None), |(held, updates)| (Some(held), Some(updates)));
    let reviewed = review.is_some();
    let mut review = review.map(|review| {
        move |ctx: &Context<'_>, base: &Snapshot<H>, updates: &mut Updates<H>| {
            for path in skip_removals {
                updates.push(path, Action::Remove);
            }
            review(ctx, base, updates)
        }
    });
    let review = review.as_mut().map(|review| review as IndexReview<'_, H>);
    let (reservation, mut updates, status) = plan(ctx, &base, &opts, specs, None, watch, None, held, review)?;
    if let Some(refresh) = refresh {
        updates.merge_refresh(refresh, &base)?;
    }
    updates.updated_skipworktree = true;
    if !reviewed {
        for path in skip_removals {
            updates.push(path, Action::Remove);
        }
    }
    if !updates.is_empty() {
        reservation.bind(base)?.check(ctx, updates)?.publish(ctx)?;
    }
    Ok(status)
}

fn report_ignored(status: &mut ExitStatus, name: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut err = std::io::stderr().lock();
    if *status == ExitStatus::Success {
        writeln!(err, "The following paths are ignored by one of your .gitignore files:").map_err(output_error)?;
    }
    err.write_all(name).and_then(|()| err.write_all(b"\n")).map_err(output_error)?;
    *status = ExitStatus::Failure;
    Ok(())
}

// Return the first ignored ancestor, not a file inside it. --ignore-missing
// also uses this for an as-yet absent submodule checkout.
pub(super) fn ignored_path<'a, H: HashKind>(
    ctx: &Context<'_>,
    base: &Snapshot<H>,
    path: &'a [u8],
    directory: bool,
) -> Result<Option<&'a [u8]>> {
    let mut rules = fori_repo::Ignore::open(&ctx.repo)?;
    let mut cleaner = crate::cleaner(&ctx.repo, &base.index)?;
    let mut data = Vec::new();
    for n in std::iter::once(0).chain(path.iter().enumerate().filter_map(|(n, &b)| (b == b'/').then_some(n))) {
        let dir = path.get(..n).ok_or_else(|| Error::invalid("ignore parent"))?;
        if !dir.is_empty() && rules.direct(dir, true).is_some_and(|m| m.ignored) {
            return Ok(Some(dir));
        }
        let file = if dir.is_empty() { b".gitignore".to_vec() } else { [dir, b"/.gitignore"].concat() };
        if cleaner.read_raw(&file, &mut data)? {
            rules.push(dir, OsStr::from_bytes(&file).into(), &data);
        }
    }
    Ok(rules.direct(path, directory).is_some_and(|m| m.ignored).then_some(path))
}

// read-cache.c: only the .gitmodules setting governs staging. A broad
// --force does not override ignore=all without an exact pathspec.
fn skip_link(
    ctx: &Context<'_>,
    modules: &fori_repo::Config,
    path: &[u8],
    specs: &[Vec<u8>],
    force: bool,
) -> Result<bool> {
    let Some(name) = modules.entries().rev().find_map(|(_, key, value)| {
        let name = key.strip_prefix(b"submodule.")?.strip_suffix(b".path")?;
        (value == Some(path)).then_some(name)
    }) else {
        return Ok(false);
    };
    let ignore = modules
        .entries()
        .rev()
        .find(|(_, key, _)| key.strip_prefix(b"submodule.").and_then(|k| k.strip_suffix(b".ignore")) == Some(name));
    if !matches!(ignore, Some((_, _, Some(b"all")))) {
        return Ok(false);
    }
    let explicit = specs.iter().any(|s| s.strip_suffix(b"/").unwrap_or(s) == path);
    let display = String::from_utf8_lossy(path);
    crate::trace::legacy(format_args!("ignore=all: {display}"));
    crate::trace::legacy(format_args!("pathspec {} pathspec", if specs.is_empty() { "no" } else { "has" }));
    if !explicit {
        crate::trace::legacy(format_args!("Pathspec to submodule does not match explicitly: {display}"));
    } else if force {
        crate::trace::legacy(format_args!("Add submodule due to --force: {display}"));
        return Ok(false);
    } else if let Some(advice) = Advice::new(ctx, "advice.addIgnoredFile", true)? {
        let message = [
            b"Skipping submodule due to ignore=all: ".as_slice(),
            path,
            b"\nUse --force if you really want to add the submodule.",
        ]
        .concat();
        let _ = advice.write(&mut std::io::stderr().lock(), &message);
    }
    Ok(true)
}

fn link_guard(ctx: &Context<'_>) -> Result<impl Fn(&[u8]) -> Result<()> + use<>> {
    let hfs = ctx.repo.config.boolean("core.protecthfs", cfg!(target_os = "macos"))?;
    let ntfs = ctx.repo.config.boolean("core.protectntfs", true)?;
    Ok(move |name: &[u8]| {
        if let Err(e) = RepoPath::checked(name, hfs, ntfs)?.check_symlink(hfs, ntfs) {
            eprintln!("error: {e}\nerror: unable to add '{}' to index", String::from_utf8_lossy(name));
            return Err(Error::invalid("adding files failed"));
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
fn plan<H: HashKind>(
    ctx: &mut Context<'_>,
    base: &Snapshot<H>,
    opts: &Options<'_>,
    specs: &[Vec<u8>],
    preview: Option<fori_work::Scan>,
    mut watch: crate::monitor::Observation,
    mut blobs: Option<&mut crate::commit::summary::Bodies<H>>,
    held: Option<working::Reservation>,
    review: Option<IndexReview<'_, H>>,
) -> Result<(working::Reservation, Updates<H>, ExitStatus)> {
    if watch.reuse && specs.is_empty() {
        return Ok((working::LockedIndex::reserve(ctx, base)?, Updates::for_image(base), ExitStatus::Success));
    }
    let mut status = ExitStatus::Success;
    // A materialized path can be outside the sparse definition even when
    // its skip-worktree bit is clear. Apply the same rule to new files.
    let included = |name: &[u8]| opts.refresh || opts.rules.as_ref().is_none_or(|rules| rules.includes(name));
    // In sparse checkouts Git treats a materialized regular file as no
    // longer skipped. update-index and explicit --sparse may stage it.
    let materialized = (opts.update_index || opts.sparse) && ctx.repo.config.boolean("core.sparsecheckout", false)?;
    let skipped = |file: &Option<FileStat>| {
        !materialized || !file.is_some_and(|f| matches!(f.mode & 0o170000, 0o100000 | 0o120000))
    };
    let literals = (!opts.picked).then(|| fori_repo::LiteralSet::new(specs.iter().map(Vec::as_slice))).flatten();
    let selected = |name: &[u8], slot: usize, directory: bool| {
        if !included(name) {
            return Ok(false);
        }
        if opts.picked {
            return Ok(specs.binary_search_by(|path| path.as_slice().cmp(name)).is_ok());
        }
        if opts.update_index {
            // update-index takes literal entries. A directory can only be
            // the gitlink itself, never a request to add its contents.
            let entry = name.strip_suffix(b"/").unwrap_or(name);
            return Ok(specs.iter().any(|s| s == entry));
        }
        match &opts.patterns {
            Some(Patterns::Paths(patterns)) if name.ends_with(b"/") => {
                Ok(patterns.directory_match(name, None)?.is_some_and(|kind| kind != fori_repo::PathMatch::Leading))
            }
            Some(Patterns::Paths(patterns)) => patterns.matches_entry(name, directory, None),
            Some(Patterns::Observed(selected)) => {
                selected.get(slot).copied().ok_or_else(|| Error::corrupt("add selection"))
            }
            None => Ok(literals.as_ref().map_or_else(
                || specs.is_empty() || specs.iter().any(|s| fori_repo::matches_literal_entry(s, name, directory)),
                |set| set.matches(name),
            )),
        }
    };
    let policy = working::policy(ctx)?;
    let check_link = link_guard(ctx)?;
    let mut directories = (!opts.update_index && ctx.repo.config.boolean("core.ignorecase", false)?)
        .then(|| directories::Directories::new(&base.index));
    use fori_work::{Literal, Scan};
    let listing = opts.listing();
    let incremental = watch.scope().active()
        && specs.is_empty()
        && preview.is_none()
        && (opts.all || opts.update)
        && opts.patterns.is_none()
        && !opts.update_index
        && !opts.picked
        && !opts.resolved
        && !opts.refresh
        && !opts.renormalize
        && !opts.intent
        && !opts.force
        && opts.chmod.is_none()
        && opts.removed.is_empty();
    let observation = match specs {
        [name] if preview.is_none() && !name.ends_with(b"/") => {
            fori_work::literal(&ctx.repo, &base.index, name, listing)?
        }
        _ => Literal::Walk,
    };
    let (scan, start, single) = match observation {
        Literal::Walk => (
            match preview {
                Some(scan) => scan,
                None if incremental => watch.scan_incremental(&ctx.repo, base, listing, true)?,
                None => {
                    let bound = fori_work::ScanPlan::literals(&ctx.repo, &base.index, specs)?;
                    let scope = bound.scope();
                    let scope = if opts.update_index {
                        scope
                    } else {
                        scope.with_leading_directory(fori_repo::common_directory(specs.iter().map(Vec::as_slice)))
                    };
                    fori_work::scan_scoped(&ctx.repo, &base.index, listing, scope)?
                }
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
    // A partial commit may name a path removed from the index but still
    // in HEAD. Do not include unrelated untracked files under that spec.
    let untracked = || {
        scan.untracked
            .iter()
            .chain(single.and_then(|_| specs.first().map(Vec::as_slice)))
            .filter(|path| opts.removed.is_empty() || opts.removed.binary_search_by(|p| p.as_slice().cmp(path)).is_ok())
    };
    let mut cursor = base.index.cursor();
    cursor.seek(start)?;
    // Menu paths came from this exact scan and are already sorted and matched.
    let mut seen = vec![(false, false); if opts.picked { 0 } else { specs.len() }];
    if !seen.is_empty() {
        for actual in &scan.tracked {
            let entry = cursor.advance()?.ok_or_else(|| Error::corrupt("scan length"))?;
            let skip = entry.flags.skip_worktree && skipped(actual);
            let mut mark = |i: usize| -> Result<()> {
                if skip && opts.sparse && !(materialized && actual.is_none() && entry.path != specs[i]) {
                    return Err(Error::unsupported("staging a skipped index entry"));
                }
                if skip || !included(entry.path) {
                    seen[i].1 = true;
                } else {
                    seen[i].0 = true;
                }
                Ok(())
            };
            if let Some(set) = &literals {
                for (i, _) in set.hits(entry.path) {
                    mark(i)?;
                }
            } else {
                for (i, spec) in specs.iter().enumerate() {
                    if fori_repo::matches_literal_entry(spec, entry.path, entry.mode == 0o160000) {
                        mark(i)?;
                    }
                }
            }
        }
    }
    let mut sparse = Vec::new();
    let mut untracked_updates = Vec::new();
    let mut ignored_dirs = std::collections::BTreeSet::new();
    for (i, (spec, (found, mut skipped))) in specs.iter().zip(seen).enumerate() {
        if found {
            let leaf = spec.strip_suffix(b"/").unwrap_or(spec);
            if !opts.update
                && !opts.force
                && !leaf.is_empty()
                && !base.index.directory(leaf).is_empty()
                && fori_work::ignored_directory(&ctx.repo, leaf)?
                && let Some(ignored) = ignored_path(ctx, base, leaf, true)?
            {
                ignored_dirs.insert(ignored);
            }
        }
        if found || opts.removed.iter().any(|p| matches(spec, p)) {
            continue;
        }
        if untracked().any(|path| {
            if !matches(spec, path) {
                return false;
            }
            if included(path) {
                return true;
            }
            skipped = true;
            false
        }) {
            continue;
        }
        if skipped {
            sparse.push(spec.as_slice());
            continue;
        }
        if !spec.is_empty() {
            let name = String::from_utf8_lossy(spec);
            let leaf = spec.strip_suffix(b"/").unwrap_or(spec);
            use rustix::fs::FileType;
            let metadata = || {
                let parent = crate::work_path::parent(ctx.root()?, leaf)?;
                use rustix::fs::{AtFlags, statat};
                statat(&parent.dir, parent.leaf, AtFlags::SYMLINK_NOFOLLOW)
                    .map_err(|e| Error::io("stat", parent.leaf, e.into()))
                    .map(|stat| FileType::from_raw_mode(stat.st_mode))
            };
            // Missing paths take precedence over existing but untracked -u arguments.
            if opts.update
                && !opts.refresh
                && !opts.renormalize
                && let Some(original) = opts.paths.get(i)
                && metadata().is_ok_and(|kind| !spec.ends_with(b"/") || kind == FileType::Directory)
            {
                if !opts.ignore_errors && !opts.resolved {
                    untracked_updates.push(OsStr::from_bytes(original));
                }
                continue;
            }
            if !opts.update
                && let Ok(kind) = metadata()
                && (kind == FileType::Directory || !spec.ends_with(b"/"))
            {
                if !opts.force
                    && let Some(ignored) = ignored_path(ctx, base, leaf, kind == FileType::Directory)?
                {
                    report_ignored(&mut status, ignored)?;
                }
                continue;
            }
            if opts.ignore_missing {
                if !opts.force && ignored_path(ctx, base, leaf, spec.ends_with(b"/"))?.is_some() {
                    report_ignored(&mut status, spec)?;
                }
                continue;
            }
            return Err(Error::invalid(format!("pathspec '{name}' did not match any files")));
        }
    }
    if !untracked_updates.is_empty() {
        for path in untracked_updates {
            crate::work_path::unmatched(path)?;
        }
        return Ok((working::LockedIndex::reserve(ctx, base)?, Updates::for_image(base), ExitStatus::Fatal));
    }
    for name in ignored_dirs.into_iter().chain(opts.pattern_ignored.iter().map(Vec::as_slice)) {
        report_ignored(&mut status, name)?;
    }
    if status == ExitStatus::Failure
        && let Some(advice) = Advice::new(ctx, "advice.addIgnoredFile", true)?
    {
        let _ = advice.write(&mut std::io::stderr().lock(), b"Use -f if you really want to add them.");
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
        if let Some(advice) = Advice::new(ctx, "advice.updateSparsePath", true)? {
            let _ = advice.write(&mut err, b"If you intend to update such entries, try one of the following:\n* Use the --sparse option.\n* Disable or modify the sparsity rules.");
        }
        status = ExitStatus::Failure;
    }
    let mut links = Vec::new();
    let mut tracked_links = Vec::new();
    let mut modules = None;
    let store = ctx.objects::<H>()?;
    let mut rules = base.index.cursor();
    let projected = if !opts.refresh
        && !opts.renormalize
        && !opts.resolved
        && !opts.intent
        && !opts.update_index
        && (!opts.ignore_removal || opts.update)
        && let Some(entry) = rules.get(b".gitattributes", 0)?
        && !entry.flags.assume_valid
        && !entry.flags.skip_worktree
        && rules.position() == 1
        && start == 0
        && scan.tracked.first().is_some_and(Option::is_none)
        && selected(entry.path, 0, false)?
    {
        // Git applies the selected removal before staging subsequent paths.
        // Do not let a deleted root rule reappear via the old index fallback.
        let mut update = Updates::for_image(base);
        update.push(entry.path, Action::Remove);
        Some(update.project(ctx, base)?)
    } else {
        None
    };
    let cleaner = Cleaner::with_blobs(&ctx.repo, projected.as_ref().unwrap_or(&base.index), |id, buf| {
        // Renormalization deliberately ignores the previous blob's CRLFs.
        if opts.renormalize {
            return Ok(());
        }
        store.read(id, buf).map(|_| ())
    })?;
    let mut cleaner = if opts.refresh { cleaner } else { cleaner.for_add() };
    let mut preflight = base.index.cursor();
    preflight.seek(start)?;
    // The scan is immutable across reservation. Decide once which entries
    // need work so `commit -a` doesn't walk attributes for every clean file
    // or decode the entire index again while holding the lock.
    let empty_blob = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut pending = Vec::new();
    let mut previous = Vec::new();
    let mut unresolved = String::new();
    let mut proofs = Vec::new();
    let mut data = Vec::new();
    let scope = if incremental { watch.scope() } else { Default::default() };
    for (offset, file) in scan.tracked.iter().enumerate() {
        let entry = preflight.advance()?.ok_or_else(|| Error::corrupt("scan length"))?;
        if !scope.tracked(entry.path) {
            continue;
        }
        if opts.resolved && (entry.stage == 0 || previous == entry.path) {
            continue;
        }
        if !selected(entry.path, start + offset, entry.mode == 0o160000)? || entry.flags.assume_valid {
            continue;
        }
        if entry.flags.skip_worktree && skipped(file) {
            if opts.sparse && !(materialized && file.is_none()) {
                return Err(Error::unsupported("staging a skipped index entry"));
            }
            continue;
        }
        if opts.resolved {
            previous.clear();
            previous.extend_from_slice(entry.path);
            if entry.mode == 0o160000 || file.is_some_and(|f| f.mode & 0o170000 == 0o040000) {
                return Err(Error::unsupported("conflict-only directory staging"));
            }
            if file.is_some_and(|f| f.mode & 0o170000 == 0o100000) {
                if cleaner.read_raw_stat(entry.path, &mut data)? != *file {
                    return Err(Error::invalid("worktree changed during conflict check"));
                }
                if has_markers(&data, &cleaner.attributes(entry.path, false)?) {
                    unresolved.push('\t');
                    unresolved.push_str(&String::from_utf8_lossy(entry.path));
                    unresolved.push('\n');
                }
                // Bind marker clearance to the exact bytes supplied to the clean filter.
                proofs.push(hash_object::<H>(ObjectKind::Blob, &data)?);
            }
        }
        if opts.intent && entry.stage != 0 {
            if !file.is_some_and(|f| matches!(f.mode & 0o170000, 0o100000 | 0o120000)) {
                return Err(Error::unsupported("intent to add a missing or directory conflict"));
            }
            pending.push(offset);
            continue;
        }
        if let Some(file) = file {
            match file.mode & 0o170000 {
                0o100000 if opts.intent => continue,
                0o100000
                    if !entry.flags.skip_worktree
                        && entry.stage == 0
                        && !opts.renormalize
                        && opts.mode(entry.path, entry.mode) == entry.mode
                        && !entry.flags.intent_to_add
                        && entry.stat.compare(
                            entry.mode,
                            &file.stat,
                            file.mode,
                            policy,
                            entry.id == empty_blob,
                            false,
                        ) == Comparison::Clean
                        && !entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds) =>
                {
                    continue;
                }
                0o100000 => cleaner.preflight(entry.path)?,
                0o040000 => {
                    if entry.stage != 0 {
                        if entry.mode != 0o160000
                            || !specs.iter().any(|spec| spec.strip_suffix(b"/").unwrap_or(spec) == entry.path)
                        {
                            return Err(Error::unsupported("unmerged directory replacement"));
                        }
                        // Conflict stages share one checkout. Record its HEAD
                        // once even when it agrees with the first stage.
                        if tracked_links.last().is_some_and(|(path, _)| *path == entry.path) {
                            continue;
                        }
                        let id = gitlink::<H>(ctx, entry.path)?
                            .ok_or_else(|| Error::unsupported("unpopulated gitlink conflict"))?;
                        tracked_links.push((entry.path, id));
                    } else if let Some(id) = gitlink::<H>(ctx, entry.path)? {
                        if entry.mode == 0o160000 && entry.id != id && !opts.update_index && !opts.refresh {
                            let manifest = match &modules {
                                Some(config) => config,
                                None => modules.insert(crate::status::submodules::manifest(ctx, &base.index)?),
                            };
                            if skip_link(ctx, manifest, entry.path, specs, opts.force)? {
                                continue;
                            }
                        }
                        tracked_links.push((entry.path, id));
                    }
                }
                0o120000 => (),
                _ => return Err(Error::unsupported("non-regular worktree entry")),
            }
        }
        pending.push(offset);
    }
    if !unresolved.is_empty() {
        return Err(Error::invalid(format!("the following paths still have conflict markers:\n{unresolved}")));
    }
    let mut proofs = proofs.into_iter();
    for (offset, path) in untracked().enumerate() {
        if !selected(path, base.index.len() + offset, false)? {
            continue;
        }
        if base.index.extension(b"sdir").is_some() {
            if opts.rules.is_none() || path.ends_with(b"/") {
                return Err(Error::unsupported("sparse addition without rules or embedded repository"));
            }
            base.index.check_sparse_addition(path)?;
        }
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
    // Publication rechecks racy survivors under lock. Here we need only
    // validate their input conversions. Probe the file early only when a
    // rejected encoding might apply: missing or stat-dirty paths need none.
    for &slot in base.index.racy() {
        let entry = base.index.entry(slot)?;
        if entry.stage == 0
            && entry.mode & 0o170000 == 0o100000
            && !entry.flags.skip_worktree
            && !entry.flags.assume_valid
            && (!selected(entry.path, slot.index(), entry.mode == 0o160000)? || opts.intent)
            && entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds)
            && let Err(error) = cleaner.preflight_input(entry.path)
            && cleaner.stat_cached(entry.path)?.is_some_and(|s| {
                entry.stat.compare(entry.mode, &s.stat, s.mode, policy, true, false) == Comparison::Clean
            })
        {
            return Err(error);
        }
    }
    let mut advice = if opts.no_warn_embedded || links.is_empty() {
        None
    } else {
        Advice::new(ctx, "advice.addEmbeddedRepo", true)?
    };
    // Unsupported conversions must not even change the directory timestamp.
    // Reserve only after every selected path passes, before the first clean filter.
    let reservation = match held {
        Some(held) => held,
        None => working::LockedIndex::reserve(ctx, base)?,
    };
    let mut transaction = store.transaction();
    let mut updates = Updates::for_image(base);
    for (path, id, stat) in links {
        opts.check_chmod(path, &mut status);
        if opts.dry || opts.verbose {
            show(ctx.out, path, false)?;
        }
        if !opts.dry {
            updates.push(path, Action::Stage(0, id, 0o160000, stat, Default::default()));
        }
        if opts.no_warn_embedded {
            continue;
        }
        use std::io::Write;
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(&[b"warning: adding embedded git repository: ".as_slice(), path, b"\n"].concat());
        if let Some(advice) = advice.take() {
            let message = [b"You've added another git repository inside your current repository.\nClones of the outer repository will not contain the contents of\nthe embedded repository and will not know how to obtain it.\nIf you meant to add a submodule, use:\n\n\tgit submodule add <url> ".as_slice(), path, b"\n\nIf you added this path by mistake, you can remove it from the\nindex with:\n\n\tgit rm --cached ", path, b"\n\nSee \"git help submodule\" for more information."].concat();
            let _ = advice.write(&mut err, &message);
        }
    }
    let mut cursor = base.index.cursor();
    let mut previous_conflict = Vec::new();
    let mut tracked_links = tracked_links.into_iter().peekable();
    let batch = !opts.dry
        && !opts.info_only
        && !opts.refresh
        && !opts.verbose
        && !opts.ignore_errors
        && (pending.len() >= 64 || scan.untracked.len() >= 64)
        && !ctx.repo.config.entries().any(|(_, k, _)| k.starts_with(b"filter."));
    let mut page = crate::stage::BlobPage::new();
    let mut record = |updates: &mut Updates<H>,
                      out: &mut dyn std::io::Write,
                      (position, mode, stat, racy): (usize, u32, StatData, bool),
                      id,
                      data: Option<&[u8]>|
     -> Result<()> {
        let slot = base.index.slot(position).ok_or_else(|| Error::corrupt("scan slot"))?;
        let entry = base.index.entry(slot)?;
        if !opts.dry
            && !opts.refresh
            && id != entry.id
            && let (Some(cache), Some(data)) = (blobs.as_deref_mut(), data)
        {
            cache.remember(id, data);
        }
        if id == entry.id && mode == entry.mode && entry.stage == 0 && !entry.flags.intent_to_add {
            // add_to_index replaces racy entries even if hashing yields the old blob.
            let changed = entry.stat != stat;
            let replace_racy = racy && !opts.update_index && !watch.still_valid(slot);
            if !opts.refresh && (changed || replace_racy || opts.renormalize || entry.flags.skip_worktree) {
                let flags = fori_index::Flags { fsmonitor_valid: false, skip_worktree: false, ..entry.flags };
                updates.push(entry.path, Action::Stage(0, id, mode, stat, flags));
            } else if changed {
                updates.push(entry.path, Action::Refresh(stat));
            }
        } else if !opts.refresh {
            if opts.dry || opts.verbose {
                show(out, entry.path, false)?;
            }
            if !opts.dry {
                updates.push(entry.path, Action::Stage(0, id, mode, stat, Default::default()));
            }
        }
        Ok(())
    };
    for offset in pending {
        let actual = scan.tracked.get(offset).ok_or_else(|| Error::corrupt("scan length"))?;
        let position = start.checked_add(offset).ok_or_else(|| Error::corrupt("scan position"))?;
        cursor.seek(position)?;
        let entry = cursor.advance()?.ok_or_else(|| Error::corrupt("scan length"))?;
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
                if entry.stage != 0 || entry.mode != 0o160000 || id != entry.id {
                    if opts.dry || opts.verbose {
                        show(ctx.out, entry.path, false)?;
                    }
                    if !opts.dry {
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
            if opts.resolved && cleaner.stat(entry.path)?.is_some() {
                return Err(Error::invalid("worktree changed during conflict check"));
            }
            if entry.stage != 0 && actual.is_none() && opts.ignore_removal && !opts.update {
                return Err(Error::invalid(format!("unable to stat '{}'", String::from_utf8_lossy(entry.path))));
            }
            if opts.refresh || opts.renormalize || (opts.ignore_removal && !opts.update) {
                continue;
            }
            if opts.dry || opts.verbose {
                show(ctx.out, entry.path, true)?;
            }
            if !opts.dry {
                updates.push(entry.path, Action::Remove);
            }
            continue;
        };
        if opts.intent {
            if entry.stage != 0 {
                if file.mode & 0o170000 == 0o120000 {
                    check_link(entry.path)?;
                    opts.check_chmod(entry.path, &mut status);
                }
                if opts.dry || opts.verbose {
                    show(ctx.out, entry.path, false)?;
                }
                if !opts.dry {
                    let id = transaction.write(ObjectKind::Blob, b"")?;
                    let mode = opts.mode(entry.path, working::mode(file, Some(entry.mode), policy)?);
                    let flags = fori_index::Flags { intent_to_add: true, ..Default::default() };
                    updates.push(entry.path, Action::Stage(0, id, mode, StatData::default(), flags));
                }
            }
            continue;
        }
        if file.mode & 0o170000 != 0o100000 {
            opts.check_chmod(entry.path, &mut status);
        }
        if file.mode & 0o170000 == 0o120000
            && !entry.flags.skip_worktree
            && entry.stage == 0
            && !opts.renormalize
            && !entry.flags.intent_to_add
            && entry.stat.compare(entry.mode, &file.stat, file.mode, policy, entry.id == empty_blob, false)
                == Comparison::Clean
            && !entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds)
        {
            continue;
        }
        let prove = opts.resolved && file.mode & 0o170000 == 0o100000;
        let expected =
            prove.then(|| proofs.next().ok_or_else(|| Error::corrupt("missing conflict proof"))).transpose()?;
        let read = (|| {
            if let Some((read, id)) = stage_large(opts, &mut cleaner, &mut transaction, entry.path, file)? {
                return Ok((read, Some(id)));
            }
            let (read, raw) = cleaner.read_for_refresh(entry.path, file, &mut data, prove)?;
            if raw != expected {
                return Err(Error::invalid("worktree changed during conflict check"));
            }
            Ok((read, None))
        })();
        let (read, streamed) = match read {
            Ok(read) => read,
            Err(e) if opts.ignore_errors && matches!(e.reason(), fori_core::Reason::Io { .. }) => {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "error: {e}");
                status = ExitStatus::Failure;
                continue;
            }
            Err(e) => return Err(e),
        };
        let prior = if entry.stage != 0 {
            base.index.cursor().get(entry.path, 2)?.map(|ours| ours.mode)
        } else {
            Some(entry.mode)
        };
        let mode = opts.mode(entry.path, working::mode(&read.stat, prior, policy)?);
        if mode == 0o120000 {
            check_link(entry.path)?;
        }
        updates.filter_ran |= read.filter_ran;
        let racy = entry.stat.is_racy(entry.mode, base.timestamp(), policy.nanoseconds);
        if racy {
            updates.compared(base.index.slot(position).ok_or_else(|| Error::corrupt("scan slot"))?);
        }
        let meta = (position, mode, read.stat.stat, racy);
        if let Some(id) = streamed {
            page.flush(&mut transaction, |m, id, bytes| record(&mut updates, ctx.out, m, id, Some(bytes)))?;
            record(&mut updates, ctx.out, meta, id, None)?;
        } else if batch {
            if page.push(meta, &mut data, None) {
                page.flush(&mut transaction, |m, id, bytes| record(&mut updates, ctx.out, m, id, Some(bytes)))?;
            }
        } else {
            let id = if opts.dry || opts.refresh || opts.info_only {
                hash_object(ObjectKind::Blob, &data)?
            } else {
                transaction.write(ObjectKind::Blob, &data)?
            };
            record(&mut updates, ctx.out, meta, id, Some(&data))?;
        }
    }
    page.flush(&mut transaction, |m, id, bytes| record(&mut updates, ctx.out, m, id, Some(bytes)))?;
    let mut page = crate::stage::BlobPage::new();
    let stage = |updates: &mut Updates<H>, (path, mode, stat): (Vec<u8>, u32, StatData), id| {
        let flags = fori_index::Flags { fsmonitor_valid: mode & 0o170000 == 0o100000, ..Default::default() };
        updates.push(&path, Action::Stage(0, id, mode, stat, flags));
        Ok(())
    };
    for (offset, path) in untracked().enumerate() {
        if path.ends_with(b"/") || !selected(path, base.index.len() + offset, false)? {
            continue;
        }
        let staged = match &mut directories {
            Some(dirs) => dirs.spelling(path)?,
            None => path,
        };
        let file = if let Some(file) = single {
            file
        } else {
            let full = ctx.root()?.join(OsStr::from_bytes(path));
            let meta = fs::symlink_metadata(&full).map_err(|e| Error::io("stat", &full, e))?;
            FileStat { mode: meta.mode(), stat: StatData::from(&meta), nlink: meta.nlink() }
        };
        if file.mode & 0o170000 == 0o120000 {
            check_link(staged)?;
        }
        if file.mode & 0o170000 != 0o100000 {
            opts.check_chmod(path, &mut status);
        }
        if opts.intent {
            if opts.dry || opts.verbose {
                show(ctx.out, path, false)?;
            }
            if !opts.dry {
                let id = transaction.write(ObjectKind::Blob, b"")?;
                let mode = opts.mode(path, working::mode(&file, None, policy)?);
                let flags = fori_index::Flags { intent_to_add: true, ..Default::default() };
                updates.push(staged, Action::Stage(0, id, mode, StatData::default(), flags));
            }
            continue;
        }
        let read = (|| {
            if let Some((read, id)) = stage_large(opts, &mut cleaner, &mut transaction, path, &file)? {
                return Ok((read, Some(id)));
            }
            cleaner.read(path, &file, &mut data).map(|read| (read, None))
        })();
        let (read, streamed) = match read {
            Ok(read) => read,
            Err(e) if opts.ignore_errors && matches!(e.reason(), fori_core::Reason::Io { .. }) => {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "error: {e}");
                status = ExitStatus::Failure;
                continue;
            }
            Err(e) => return Err(e),
        };
        let mode = opts.mode(path, working::mode(&read.stat, None, policy)?);
        updates.filter_ran |= read.filter_ran;
        if opts.dry || opts.verbose {
            show(ctx.out, path, false)?;
        }
        if let Some(id) = streamed {
            if !opts.dry {
                page.flush(&mut transaction, |m, id, _| stage(&mut updates, m, id))?;
                stage(&mut updates, (staged.to_vec(), mode, read.stat.stat), id)?;
            }
        } else if batch {
            if page.push((staged.to_vec(), mode, read.stat.stat), &mut data, None) {
                page.flush(&mut transaction, |m, id, _| stage(&mut updates, m, id))?;
            }
        } else if !opts.dry {
            let id = if opts.info_only {
                hash_object(ObjectKind::Blob, &data)?
            } else {
                transaction.write(ObjectKind::Blob, &data)?
            };
            let flags = fori_index::Flags { fsmonitor_valid: mode & 0o170000 == 0o100000, ..Default::default() };
            updates.push(staged, Action::Stage(0, id, mode, read.stat.stat, flags));
        }
    }
    page.flush(&mut transaction, |m, id, _| stage(&mut updates, m, id))?;
    watch.apply(&ctx.repo, base, &scan, crate::monitor::Pass::Stage { start }, &mut updates)?;
    if let Some(review) = review {
        if status != ExitStatus::Success {
            return Err(Error::invalid("cannot complete ordered index edits"));
        }
        review(ctx, base, &mut updates)?;
    }
    updates.check_paths(ctx)?;
    transaction.commit()?;
    Ok((reservation, updates, status))
}
