//! Branch transition: plan then revalidate under index.lock, write files, publish index,
//! create/reset a branch if needed, then move HEAD and finish branch state.
use crate::{
    Context, ExitStatus,
    branch::change::{self, tracking},
    checkout_index,
    effects::{
        index::{Action, LockedIndex, Updates},
        refs,
    },
    restore::{Leaves, conflict},
    revision,
    stage::Store,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, RepoPath, Result, Sha1, Sha256, hash_object};
use fori_diff::Item;
use fori_index::Comparison;
use fori_odb::ObjectStore;
use fori_refs::{Follow, RefName, RefStore, Resolved};
use fori_work::checkout::{Change, Decision, Disk, Mode, PathState, Refusal, Trees, Worktree, plan};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
};

mod detached;
pub(super) mod nested;
mod sparse;
pub(super) use sparse::target as sparse_target;

type ReconnectCheck<'a> = &'a dyn Fn(&fori_repo::Repository) -> Result<()>;

#[derive(Default)]
struct Options<'a> {
    name: Option<&'a [u8]>,
    create: Option<&'a [u8]>,
    replace: bool,
    discard: bool,
    force: bool,
    preserve_ignored: bool,
    merge: bool,
    style: Option<fori_diff::text::merge::Style>,
    detach: bool,
    orphan: bool,
    create_log: bool,
    track: tracking::Mode,
    guess: Option<bool>,
    branch_only: bool,
    quiet: bool,
    checkout: bool,
    plain_create: bool,
    recurse: bool,
    bisect: Option<Bisect>,
    ignore_other_worktrees: bool,
    reconnected: Option<ReconnectCheck<'a>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Bisect {
    Preview,
    Move,
    Reset,
    QuietReset,
}

pub(super) fn bisect(ctx: &mut Context<'_>, name: &[u8], phase: Bisect) -> Result<ExitStatus> {
    if name.is_empty()
        || name.starts_with(b"-")
        || ctx.repo.config.boolean("submodule.recurse", false)?
        || ctx.repo.config.boolean("core.sparsecheckout", false)?
    {
        return Err(Error::unsupported("bisect checkout target or worktree"));
    }
    let opts = Options {
        name: Some(name),
        quiet: phase != Bisect::Reset,
        checkout: true,
        guess: Some(false),
        bisect: Some(phase),
        ignore_other_worktrees: matches!(phase, Bisect::Reset | Bisect::QuietReset),
        ..Options::default()
    };
    checked_switch(ctx, opts)
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    parse(ctx, args, false)
}

pub(crate) enum Reconnected<'a> {
    Detached(&'a [u8]),
    Staged(&'a [u8]),
    Current,
    Branch { branch: &'a [u8], start: &'a [u8] },
}

// A first checkout must still own its empty destination under index.lock.
pub(crate) fn checkout_reconnected(
    ctx: &mut Context<'_>,
    target: Reconnected<'_>,
    verify: ReconnectCheck<'_>,
) -> Result<ExitStatus> {
    let opts = Options {
        checkout: true,
        quiet: true,
        force: true,
        discard: true,
        reconnected: Some(verify),
        ..Default::default()
    };
    let opts = match target {
        Reconnected::Detached(hex) => Options { name: Some(hex), detach: true, ..opts },
        Reconnected::Staged(hex) => Options { name: Some(hex), detach: true, force: false, discard: false, ..opts },
        Reconnected::Current => opts,
        Reconnected::Branch { branch, start } => {
            Options { name: Some(start), create: Some(branch), replace: true, ..opts }
        }
    };
    checked_switch(ctx, opts)
}

pub(crate) fn checkout(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    use crate::restore::patch::{self, Target};
    if let Some(end) = patch::requested(Target::Checkout, args) {
        return patch::run(ctx, Target::Checkout, args, end);
    }
    // A file supplies path operands even without `--`. Never reinterpret
    // decoded records or an empty list as a request to switch branches.
    if crate::reset::has_path_file(args) {
        return crate::restore::checkout_selected(ctx, args, &[], true);
    }
    crate::add::patch::check_standalone(args)?;
    let mut words = args.iter().enumerate();
    let separator = loop {
        let Some((i, arg)) = words.next() else { break None };
        if arg == "--" {
            break Some(i);
        }
        if conflict::takes_style(arg.as_bytes()) {
            words.next();
        }
    };
    if let Some(pos) = separator {
        let (before, rest) = args.split_at(pos);
        if before.len() > 1 && before.iter().all(|arg| !arg.as_bytes().starts_with(b"-")) {
            return Err(Error::invalid(format!("only one reference expected, {} given.", before.len())));
        }
        if let Some((_, paths)) = rest.split_first()
            && !paths.is_empty()
        {
            return crate::restore::checkout_paths(ctx, before, paths);
        }
    } else {
        let mut ordered = Vec::new();
        let Some((args, n)) = path_arguments(args, &mut ordered) else { return parse(ctx, args, true) };
        let (before, paths) = args.split_at(n);
        if let Some(first) = paths.first() {
            return match ctx.repo.layout.format {
                Format::Sha1 => implicit::<Sha1>(ctx, args, before, paths, first.as_bytes()),
                Format::Sha256 => implicit::<Sha256>(ctx, args, before, paths, first.as_bytes()),
            };
        }
    }
    parse(ctx, args, true)
}

// Keep branch-only options and their values with the branch parser. Only
// reorder when an option actually follows a possible path operand.
fn path_arguments<'a>(args: &'a [OsString], ordered: &'a mut Vec<OsString>) -> Option<(&'a [OsString], usize)> {
    let mut words = args.iter().enumerate();
    let mut count = 0;
    let mut paths = Vec::new();
    while let Some((i, arg)) = words.next() {
        let raw = arg.as_bytes();
        if raw == b"-" || !raw.starts_with(b"-") {
            if !ordered.is_empty() {
                paths.push(arg.clone());
            }
            continue;
        }
        match raw {
            b"--end-of-options" => (),
            b"--quiet"
            | b"--no-quiet"
            | b"--no-progress"
            | b"--recurse-submodules"
            | b"--no-recurse-submodules"
            | b"--force"
            | b"--no-force"
            | b"--detach"
            | b"--no-detach" => (),
            flag if occupancy_option(flag).is_some() => (),
            [b'-', flags @ ..] if !flags.is_empty() && flags.iter().all(|c| b"qm23fd".contains(c)) => (),
            flag if guess_option(flag).is_some() || crate::restore::overlay_option(flag).is_some() => (),
            flag if conflict::path_option(flag) => (),
            _ => return None,
        }
        let end = if conflict::takes_style(raw) { words.next()?.0 + 1 } else { i + 1 };
        if i != count {
            if ordered.is_empty() {
                ordered.extend_from_slice(&args[..count]);
                paths.extend_from_slice(&args[count..i]);
            }
            ordered.extend_from_slice(&args[i..end]);
        }
        count += end - i;
        if raw == b"--end-of-options" {
            if !ordered.is_empty() {
                paths.extend_from_slice(&args[end..]);
            }
            break;
        }
    }
    if ordered.is_empty() {
        return Some((args, count));
    }
    ordered.extend(paths);
    Some((ordered, count))
}

fn implicit<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    before: &[OsString],
    paths: &[OsString],
    name: &[u8],
) -> Result<ExitStatus> {
    let name = checkout_name(name);
    match checkout_revision::<H>(ctx, name) {
        Ok(_) if paths.len() > 1 => {
            // A lone branch wins over a file. With implicit paths the
            // source must be unambiguous in the caller's directory.
            verify_non_filename(ctx, name)?;
            let (source, rest) = args.split_at(before.len() + 1);
            crate::restore::checkout_selected(ctx, source, rest, true)
        }
        Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) && name != b"HEAD" => {
            if paths.len() == 1 {
                if name.windows(3).any(|w| w == b"...") && !ctx.cwd.join(OsStr::from_bytes(name)).exists() {
                    return parse(ctx, args, true);
                }
                let store = refs::store::<H>(ctx)?;
                let opts = Options {
                    name: Some(name),
                    checkout: true,
                    guess: before.iter().rev().find_map(|arg| guess_option(arg.as_bytes())),
                    ..Default::default()
                };
                if guess(ctx, &*store, &opts)?.is_some() {
                    return parse(ctx, args, true);
                }
            }
            crate::restore::checkout_selected(ctx, before, paths, true)
        }
        _ => parse(ctx, args, true),
    }
}

pub(super) fn verify_non_filename(ctx: &Context<'_>, name: &[u8]) -> Result<()> {
    if filename(ctx, name)? {
        return Err(Error::invalid(format!(
            "ambiguous argument '{}': both revision and filename\nUse '--' to separate paths from revisions, like this:\n'git <command> [<revision>...] -- [<file>...]'",
            String::from_utf8_lossy(name)
        )));
    }
    Ok(())
}

fn filename(ctx: &Context<'_>, name: &[u8]) -> Result<bool> {
    let path = ctx.cwd.join(OsStr::from_bytes(name));
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => Ok(false),
        Err(e) => Err(Error::io("inspect checkout source", path, e)),
    }
}

pub(super) fn occupancy_option(arg: &[u8]) -> Option<bool> {
    match arg {
        b"--ignore-other-worktrees" => Some(true),
        b"--no-ignore-other-worktrees" => Some(false),
        _ => None,
    }
}

pub(super) fn guess_option(arg: &[u8]) -> Option<bool> {
    match arg {
        b"--guess" => Some(true),
        b"--no-guess" => Some(false),
        _ => None,
    }
}

pub(super) fn checkout_option(flag: &[u8], force: &mut bool, detach: &mut bool) -> bool {
    match flag {
        b"f" | b"--force" => *force = true,
        b"--no-force" => *force = false,
        b"d" | b"--detach" => *detach = true,
        b"--no-detach" => *detach = false,
        _ => return false,
    }
    true
}

pub(super) fn detach_path(path: &[u8]) -> Error {
    Error::invalid(format!("git checkout: --detach does not take a path argument '{}'", String::from_utf8_lossy(path)))
}

const CREATE: &[u8] = b"create";
const REPLACE: &[u8] = b"force-create";
const ORPHAN: &[u8] = b"orphan";
const DISCARD: &[u8] = b"discard-changes";
const DETACH: &[u8] = b"detach";

fn branch_option(arg: &[u8], checkout: bool) -> Option<&[u8]> {
    let raw = arg.strip_prefix(b"--")?;
    let name = raw.split(|&b| b == b'=').next()?;
    let name = name.strip_prefix(b"no-").unwrap_or(name);
    let matches = ORPHAN.starts_with(name)
        || checkout && b"force".starts_with(name)
        || !checkout && [CREATE, REPLACE, DISCARD, DETACH].iter().any(|n| n.starts_with(name));
    (!name.is_empty() && matches).then_some(raw)
}

fn parse(ctx: &mut Context<'_>, args: &[OsString], checkout: bool) -> Result<ExitStatus> {
    // Only the exact `checkout -b <branch>` form gets switch -c's
    // implicit-HEAD shortcut; even an extra -q makes checkout write.
    let plain_create = !checkout || matches!(args, [flag, _] if flag == "-b");
    let mut opts = Options { checkout, plain_create, ..Options::default() };
    // A negation clears only its own destination, even after a mixed cluster.
    let (mut replace, mut orphan) = (None, None);
    let mut conflicts = conflict::Choice::default();
    let mut recurse = ctx.repo.config.boolean("submodule.recurse", false)?;
    let mut literal = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" if !literal && args.len() == 0 => {
                opts.branch_only = true;
                break;
            }
            b"--" | b"--end-of-options" if !literal => literal = true,
            name if literal => {
                if opts.name.is_none() {
                    opts.name = Some(name);
                } else if checkout && opts.detach {
                    return Err(detach_path(name));
                } else {
                    return Err(Error::unsupported("checkout paths"));
                }
            }
            b"--quiet" => opts.quiet = true,
            b"--no-quiet" => opts.quiet = false,
            // No progress meter. Branch messages are controlled separately.
            b"--progress" | b"--no-progress" => (),
            flag if let Some(ignore) = occupancy_option(flag) => opts.ignore_other_worktrees = ignore,
            flag if let Some(guess) = guess_option(flag) => opts.guess = Some(guess),
            b"--no-recurse-submodules" => recurse = false,
            b"--recurse-submodules" => recurse = true,
            b"--track" | b"--track=direct" => opts.track = tracking::Mode::Direct,
            b"--no-track" => opts.track = tracking::Mode::None,
            b"--track=inherit" => opts.track = tracking::Mode::Inherit,
            value if value.starts_with(b"--track=") => return change::invalid_track(),
            flag if flag.starts_with(b"--") && checkout_option(flag, &mut opts.force, &mut opts.detach) => (),
            flag if conflict::merge_option(flag) => {
                let command = if checkout { conflict::Command::Checkout } else { conflict::Command::Switch };
                if !conflicts.long(flag, command, || args.next().map(|a| a.as_bytes()))? {
                    return Ok(ExitStatus::Usage);
                }
            }
            flag if let Some(raw) = branch_option(flag, checkout) => {
                // Keep competing names in table order. Exact --force is handled above.
                let names: &[&[u8]] = if checkout {
                    &[ORPHAN, b"overwrite-ignore", b"ours", b"force"]
                } else {
                    &[CREATE, REPLACE, DISCARD, DETACH, b"force", ORPHAN, b"overwrite-ignore"]
                };
                let Some((name, enabled)) = crate::options::long_option(raw, names)? else {
                    return Ok(ExitStatus::Usage);
                };
                let attached = raw.splitn(2, |&b| b == b'=').nth(1);
                if attached.is_some() && (!enabled || matches!(name, DISCARD | DETACH | b"force")) {
                    return crate::options::no_value(name, enabled);
                }
                let slot = match name {
                    CREATE => &mut opts.create,
                    REPLACE => &mut replace,
                    ORPHAN => &mut orphan,
                    DISCARD => {
                        opts.discard = enabled;
                        continue;
                    }
                    DETACH => {
                        opts.detach = enabled;
                        continue;
                    }
                    b"force" => {
                        opts.force = enabled;
                        continue;
                    }
                    _ => return Err(Error::unsupported("branch checkout option")),
                };
                *slot = if enabled {
                    let Some(value) = attached.or_else(|| args.next().map(|a| a.as_bytes())) else {
                        eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(name));
                        return Ok(ExitStatus::Usage);
                    };
                    Some(value)
                } else {
                    None
                };
            }
            b"--no-overwrite-ignore" => opts.preserve_ignored = true,
            b"--overwrite-ignore" => opts.preserve_ignored = false,
            [b'-', c, ..] if *c != b'-' => {
                use crate::options::{Argument, Flags};
                if matches!(c, b'f' | b'd' | b'm' | b'q')
                    && crate::options::short_typo(arg.as_bytes(), &[b"force", b"detach", b"merge", b"quiet"])
                {
                    return Ok(ExitStatus::Usage);
                }
                let mut flags = Flags::new(std::slice::from_ref(arg));
                while let Some(Argument::Flag(flag)) = flags.next() {
                    match flag {
                        b"q" => opts.quiet = true,
                        flag if checkout_option(flag, &mut opts.force, &mut opts.detach) => (),
                        b"m" => conflicts.merge = Some(true),
                        b"l" if checkout => opts.create_log = true,
                        b"t" => {
                            let Some(mode) = change::short_track(flags.value().unwrap_or_default()) else {
                                return change::invalid_track();
                            };
                            opts.track = mode;
                        }
                        flag if matches!((checkout, flag), (true, b"b" | b"B") | (false, b"c" | b"C")) => {
                            let Some(name) = flags.value().or_else(|| args.next().map(|a| a.as_bytes())) else {
                                eprintln!("error: switch `{}' requires a value", char::from(flag[0]));
                                return Ok(ExitStatus::Usage);
                            };
                            if matches!(flag, b"B" | b"C") {
                                replace = Some(name);
                            } else {
                                opts.create = Some(name);
                            }
                        }
                        _ => return Err(Error::unsupported("branch checkout option")),
                    }
                }
            }
            name if name.starts_with(b"-") && name != b"-" => return Err(Error::unsupported("branch checkout option")),
            name if opts.name.is_none() => opts.name = Some(name),
            _ if checkout && opts.track != tracking::Mode::Auto => {
                return Err(Error::invalid("'--track' cannot be used with updating paths"));
            }
            path if checkout && opts.detach => return Err(detach_path(path)),
            _ => return Err(Error::unsupported("checkout paths")),
        }
    }
    if [opts.create, replace, orphan].into_iter().flatten().count() > 1 {
        return Err(Error::invalid(if checkout {
            "options '-b', '-B', and '--orphan' cannot be used together"
        } else {
            "options '-c', '-C', and '--orphan' cannot be used together"
        }));
    }
    opts.create = opts.create.or(replace).or(orphan);
    opts.replace = replace.is_some();
    opts.orphan = orphan.is_some();
    // Even --no-track selects a new branch name. Validate it before force can discard edits.
    if opts.track != tracking::Mode::Auto && opts.create.is_none() {
        let name = opts.name.ok_or_else(|| Error::invalid("--track needs a branch name"))?;
        let name = name.strip_prefix(b"refs/").unwrap_or(name);
        let name = name.strip_prefix(b"remotes/").unwrap_or(name);
        let short = name.splitn(2, |&b| b == b'/').nth(1).filter(|s| !s.is_empty()).ok_or_else(|| {
            Error::invalid(if checkout { "missing branch name; try -b" } else { "missing branch name; try -c" })
        })?;
        opts.create = Some(short);
    }
    if opts.create_log && opts.orphan {
        return Err(Error::unsupported("checkout reflog without branch creation"));
    }
    opts.discard |= opts.force;
    opts.merge = conflicts.merging();
    opts.style = conflicts.style;
    if opts.merge && opts.discard {
        return Err(Error::invalid(if opts.force {
            "'-f' cannot be used with '-m'"
        } else {
            "'--discard-changes' cannot be used with '--merge'"
        }));
    }
    if opts.merge && opts.orphan {
        return Err(Error::invalid("incompatible checkout merge options"));
    }
    if opts.orphan && opts.track != tracking::Mode::Auto {
        return Err(Error::invalid("'--orphan' cannot be used with '-t'"));
    }
    if opts.orphan && !checkout && opts.name.is_some() {
        return Err(Error::invalid("'--orphan' cannot take <start-point>"));
    }
    if opts.detach && opts.create.is_some() {
        return Err(Error::invalid("'--detach' cannot be used with '-b/-B/--orphan'"));
    }
    if !checkout && opts.name.is_none() && opts.create.is_none() && !opts.detach {
        return Err(Error::invalid("missing branch or commit argument"));
    }
    let config = &ctx.repo.config;
    opts.recurse = recurse;
    if (opts.merge || opts.orphan) && (recurse || config.boolean("core.sparsecheckout", false)?) {
        return Err(Error::unsupported("sparse or recursive branch checkout"));
    }
    checked_switch(ctx, opts)
}

fn check_operation<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    checkout: bool,
    resetting: bool,
    squash: bool,
) -> Result<Option<crate::pull::autostash::Saved<H>>> {
    let saved = match store.read(RefName::new(b"MERGE_AUTOSTASH")?)? {
        None => None,
        Some(fori_refs::Target::Direct(id, _)) if checkout => Some(crate::pull::autostash::Saved::resume(ctx, id)?),
        Some(_) => return Err(Error::unsupported("checkout during another operation")),
    };
    if !checkout {
        if ctx.repo.layout.git_dir.join("MERGE_HEAD").is_file() {
            return Err(Error::invalid(
                "cannot switch branch while merging\nConsider \"git merge --quit\" or \"git worktree add\".",
            ));
        }
        for name in [b"CHERRY_PICK_HEAD".as_slice(), b"REVERT_HEAD"] {
            if store.read(RefName::new(name)?)?.is_some() {
                return Err(Error::invalid("cannot switch branch during a cherry-pick or revert"));
            }
        }
    }
    // Checkout and bisect reset leave rebase journals alone, but not a sequencer.
    for file in ["MERGE_HEAD", "rebase-apply", "rebase-merge", "sequencer", "MERGE_MSG", "SQUASH_MSG"] {
        if checkout && file != "sequencer"
            || resetting && matches!(file, "rebase-apply" | "rebase-merge")
            || squash && matches!(file, "MERGE_MSG" | "SQUASH_MSG")
        {
            continue;
        }
        if ctx.repo.layout.git_dir.join(file).try_exists().map_err(|e| Error::io("inspect operation", file, e))? {
            return Err(Error::unsupported("checkout during another operation"));
        }
    }
    Ok(saved)
}

fn checked_switch(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    // Bisect drives checkout itself. Its state belongs to bisect, not to
    // the branch transition; only switch warns about it.
    if !opts.checkout && ctx.repo.layout.git_dir.join("BISECT_LOG").is_file() {
        eprintln!("warning: you are switching branch while bisecting");
    }
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    let _ = hooks.configured("post-checkout")?;
    match ctx.repo.layout.format {
        Format::Sha1 => apply::<Sha1>(ctx, opts),
        Format::Sha256 => apply::<Sha256>(ctx, opts),
    }
}

pub(super) fn checkout_name(name: &[u8]) -> &[u8] {
    if name == b"-" { b"@{-1}" } else { name }
}

pub(super) fn checkout_revision<H: HashKind>(ctx: &Context<'_>, name: &[u8]) -> Result<revision::Revision<H>> {
    // The revision parser expects decimal digits, while checkout also accepts
    // leading whitespace and a plus sign in a checkout ordinal.
    if let Some(index) = crate::branch::previous_index(name) {
        return revision::resolve(ctx, format!("@{{-{}}}", index + 1).as_bytes());
    }
    revision::resolve(ctx, name)
}

fn previous_at<H: HashKind>(store: &dyn RefStore<H>, index: usize) -> Result<Option<Vec<u8>>> {
    // Reflog text is a former name, never a fresh revision expression.
    Ok(crate::refs::previous_in(store, index)?
        .filter(|name| !name.starts_with(b"-") && RefName::new(&[b"refs/heads/".as_slice(), name].concat()).is_ok()))
}

struct Destination<H: HashKind> {
    id: Id<H>,
    branch: Option<Vec<u8>>,
    label: Vec<u8>,
    start: Vec<u8>,
    existing: Option<Id<H>>,
}

fn expected_branch(start: &[u8], resolved: Option<&[u8]>, advice: bool) -> Error {
    let (kind, name) = match resolved {
        Some(name) if let Some(tag) = name.strip_prefix(b"refs/tags/") => ("tag ", tag),
        Some(name) if let Some(remote) = name.strip_prefix(b"refs/remotes/") => ("remote branch ", remote),
        Some(name) => ("", name),
        None => ("commit ", start),
    };
    let mut message = format!("a branch is expected, got {kind}'{}'", String::from_utf8_lossy(name));
    if advice {
        message.push_str("\nhint: If you want to detach HEAD at the commit, try again with the --detach option.");
    }
    Error::invalid(message)
}

fn commit_target<H: HashKind>(objects: &ObjectStore<H>, id: Id<H>, start: &[u8]) -> Result<Id<H>> {
    let (peeled, kind) = fori_history::peel(objects, id, fori_history::Peel::Tags, &mut Vec::new())?;
    match kind {
        ObjectKind::Commit => Ok(peeled),
        ObjectKind::Tree => {
            Err(Error::invalid(format!("Cannot switch branch to a non-commit '{}'", String::from_utf8_lossy(start))))
        }
        _ => Err(Error::invalid(format!("unable to read tree ({id})"))),
    }
}

fn resolve<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    opts: &Options<'_>,
    old: &Resolved<H>,
    objects: &ObjectStore<H>,
) -> Result<Destination<H>> {
    let input = opts.name.unwrap_or(b"HEAD");
    let selector = checkout_name(input);
    let missing = || {
        if let Some(branch) =
            opts.create.filter(|_| !selector.starts_with(b"@{-") || opts.checkout && !opts.branch_only)
        {
            Error::invalid(format!(
                "'{}' is not a commit and a branch '{}' cannot be created from it",
                String::from_utf8_lossy(input),
                String::from_utf8_lossy(branch)
            ))
        } else {
            Error::invalid(format!("invalid reference: {}", String::from_utf8_lossy(selector)))
        }
    };
    let base = selector.split(|b| matches!(b, b'^' | b'~')).next().unwrap_or_default();
    let start = match selector {
        b"@" => b"HEAD".to_vec(),
        _ if let Some(index) = crate::branch::previous_index(base) => {
            let mut prior = previous_at(store, index)?.ok_or_else(missing)?;
            prior.extend_from_slice(&selector[base.len()..]);
            prior
        }
        name if opts.create.is_none() && !opts.detach && revision::upstream_selector(name) => {
            let upstream = revision::resolve::<H>(ctx, name)?;
            upstream.name.as_deref().and_then(|s| s.strip_prefix(b"refs/heads/")).unwrap_or(name).to_vec()
        }
        name => name.to_vec(),
    };
    let full = match opts.create {
        Some(name) => change::branch_name(ctx, name)?,
        None => [b"refs/heads/".as_slice(), &start].concat(),
    };
    let label = full.strip_prefix(b"refs/heads/").ok_or_else(|| Error::invalid("invalid branch name"))?.to_vec();
    if label.is_empty() || label.starts_with(b"-") {
        return Err(Error::invalid("invalid branch name"));
    }
    // Detaching changes how HEAD is published, not the precedence of a local
    // branch over a tag. Internal callers already supplied an exact commit.
    let existing = if opts.detach && (opts.reconnected.is_some() || opts.bisect.is_some()) {
        None
    } else if let Ok(name) = RefName::new(&full) {
        store.resolve(name)?.id
    } else {
        None
    };
    let branch = if opts.create.is_some() {
        if existing.is_some() && !opts.replace {
            return Err(Error::invalid(format!("a branch named '{}' already exists", String::from_utf8_lossy(&label))));
        }
        Some(full)
    } else if existing.is_some() {
        if ctx.repo.config.boolean("core.warnambiguousrefs", true)?
            && store.read(RefName::new(&[b"refs/tags/".as_slice(), &label].concat())?)?.is_some()
        {
            eprintln!("warning: refname '{}' is ambiguous.", String::from_utf8_lossy(selector));
        }
        (!opts.detach).then_some(full)
    } else {
        None
    };
    // Bisect reset returns to the original branch with --ignore-other-worktrees.
    if !opts.ignore_other_worktrees
        && let Some(name) = branch.as_deref().filter(|name| *name != old.name)
    {
        crate::worktree::check_branch(ctx, store, name, false)?;
    }
    let resolve_start = || {
        if opts.create.is_some() && opts.name.is_some() {
            named_source(ctx, objects, &start, &start, !opts.orphan)
        } else {
            revision::strict_in(ctx, &start, objects)
        }
    };
    let mut resolved = None;
    let id = match (opts.create, existing) {
        (None, Some(id)) => id,
        _ if start.windows(3).any(|w| w == b"...") => checkout_base(ctx, objects, &start)?,
        _ => match resolve_start() {
            Err(e) if revision::is_missing(&e) => return Err(missing()),
            result => {
                let rev = result?;
                resolved = rev.name;
                rev.id
            }
        },
    };
    let id = commit_target(objects, id, &start)?;
    if branch.is_none() && !opts.checkout && !opts.detach {
        let advice = crate::advice(&ctx.repo.config, "advice.suggestdetachinghead")?;
        return Err(expected_branch(&start, resolved.as_deref(), advice));
    }
    Ok(Destination { id, branch, label, start, existing })
}

fn named_source<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    start: &[u8],
    spelling: &[u8],
    creating: bool,
) -> Result<revision::Revision<H>> {
    let local = [b"refs/heads/".as_slice(), start].concat();
    let Ok(name) = RefName::new(&local) else { return revision::strict_in(ctx, start, objects) };
    let (mut rev, ambiguous) =
        revision::parse_named::<H>(ctx, start, revision::ambiguity::Hint::Any, start == spelling, &mut false)?;
    if ambiguous && start != spelling {
        eprintln!("warning: refname '{}' is ambiguous.", String::from_utf8_lossy(spelling));
    }
    // Branch creation resolves its start again. Reject conflicting interpretations
    // before discarding any edits, even when ambiguity warnings are disabled.
    let conflict = || Error::invalid(format!("ambiguous object name: '{}'", String::from_utf8_lossy(start)));
    if creating && ambiguous {
        return Err(conflict());
    }
    if rev.name.as_deref() != Some(&local)
        && (ambiguous || !ctx.repo.config.boolean("core.warnambiguousrefs", true)?)
        && let Some(id) = refs::store::<H>(ctx)?.resolve(name)?.id
    {
        if creating && id != rev.id {
            return Err(conflict());
        }
        rev.id = id;
        rev.name = Some(local);
    }
    Ok(rev)
}

#[derive(Clone, Copy, Default)]
pub(super) enum Source {
    #[default]
    Restore,
    Checkout,
    BeforeList {
        detach: bool,
    },
}

pub(super) struct PathSource<I> {
    pub tree: I,
    pub treeish: I,
    pub reference: Option<Vec<u8>>,
}

pub(super) fn source_tree<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    name: &[u8],
    source: Source,
) -> Result<PathSource<Id<H>>> {
    let missing = || {
        let label = String::from_utf8_lossy(name);
        match source {
            Source::Checkout => Error::invalid(format!("invalid reference: {label}")),
            Source::Restore => Error::invalid(format!("could not resolve '{label}'")),
            Source::BeforeList { detach: true } => detach_path(name),
            Source::BeforeList { detach: false } => {
                Error::invalid("'--pathspec-from-file' and pathspec arguments cannot be used together")
            }
        }
    };
    let explain = |e| if revision::is_missing(&e) { missing() } else { e };
    if matches!(name, b"HEAD" | b"@") {
        let head = revision::strict_in(ctx, b"HEAD", objects).map_err(explain)?;
        let tree = revision::tree(objects, head.id, &mut Vec::new())?;
        return Ok(PathSource { tree, treeish: head.id, reference: head.name });
    }
    let (id, reference) = if !name.contains(&b':') && name.windows(3).any(|w| w == b"...") {
        checkout_base(ctx, objects, name).map(|id| (id, None))
    } else {
        let prior;
        let start = if let Some(index) = crate::branch::previous_index(name) {
            prior = previous_at(&*refs::store::<H>(ctx)?, index)?.ok_or_else(missing)?;
            &prior[..]
        } else {
            name
        };
        named_source(ctx, objects, start, name, false).map(|rev| (rev.id, rev.name))
    }
    .map_err(explain)?;
    let mut scratch = Vec::new();
    let (peeled, kind) = fori_history::peel(objects, id, fori_history::Peel::Tags, &mut scratch)?;
    let (tree, treeish) = match kind {
        ObjectKind::Tree => (peeled, id),
        ObjectKind::Commit => (revision::tree(objects, peeled, &mut scratch)?, peeled),
        _ => return Err(Error::invalid(format!("unable to read tree ({id})"))),
    };
    Ok(PathSource { tree, treeish, reference })
}

fn checkout_base<H: HashKind>(ctx: &Context<'_>, objects: &ObjectStore<H>, name: &[u8]) -> Result<Id<H>> {
    let invalid = || Error::invalid(format!("invalid reference: {}", String::from_utf8_lossy(name)));
    let pos = name.windows(3).position(|w| w == b"...").ok_or_else(invalid)?;
    let (a, rest) = name.split_at(pos);
    let b = rest.strip_prefix(b"...").ok_or_else(invalid)?;
    let tip = |arg: &[u8]| {
        let arg = if arg.is_empty() { b"HEAD".as_slice() } else { arg };
        let (rev, _) = revision::parse_named::<H>(ctx, arg, revision::ambiguity::Hint::Any, true, &mut false)?;
        fori_history::peel(objects, rev.id, fori_history::Peel::To(ObjectKind::Commit), &mut Vec::new()).map(|r| r.0)
    };
    let bases = crate::ranges::history(ctx, objects)?.merge_bases(tip(a)?, &[tip(b)?])?;
    match bases.as_slice() {
        [id] => Ok(*id),
        _ => Err(invalid()),
    }
}

fn guess<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, opts: &Options<'_>) -> Result<Option<Vec<u8>>> {
    let Some(short) = opts.name else { return Ok(None) };
    if opts.create.is_some()
        || matches!(short, b"HEAD" | b"-")
        || opts.track != tracking::Mode::Auto
        || !opts.guess.unwrap_or(ctx.repo.config.boolean("checkout.guess", true)?)
    {
        return Ok(None);
    }
    let command = if opts.checkout { "checkout" } else { "switch" };
    let remote = remote_candidate(ctx, store, short, Guess::Command(command))?;
    if remote.is_some() {
        // A trailing separator selects a branch even when a local path has the same name.
        if opts.checkout && !opts.branch_only && filename(ctx, short)? {
            return Err(Error::invalid(format!(
                "'{}' could be both a local file and a tracking branch.\nPlease use -- (and optionally --no-guess) to disambiguate",
                String::from_utf8_lossy(short)
            )));
        }
        if opts.detach {
            return Err(Error::invalid("'--detach' cannot be used with '-b/-B/--orphan'"));
        }
    }
    Ok(remote)
}

enum Guess<'a> {
    Command(&'static str),
    Worktree { implicit: bool, advice_path: Option<&'a OsStr> },
}

pub(super) fn remote_for<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    short: &[u8],
    implicit: bool,
    advice_path: Option<&OsStr>,
) -> Result<Option<Vec<u8>>> {
    remote_candidate(ctx, store, short, Guess::Worktree { implicit, advice_path })
}

fn remote_candidate<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    short: &[u8],
    guess: Guess<'_>,
) -> Result<Option<Vec<u8>>> {
    let full = [b"refs/heads/".as_slice(), short].concat();
    let Ok(name) = RefName::new(&full) else { return Ok(None) };
    if store.resolve(name)?.id.is_some() {
        return Ok(None);
    }
    // Resolve the first mapping per remote before looking for its local ref. A missing
    // destination does not authorize switching to a later mapping of the same source.
    let mut maps = std::collections::BTreeMap::new();
    let mut remotes = Vec::new();
    for (remote, value) in ctx.repo.config.remote_fields(b".fetch") {
        maps.entry(remote)
            .or_insert_with(|| {
                remotes.push(remote);
                crate::for_each_ref::tracking::FetchMap::new(false)
            })
            .add(value)?;
    }
    let mut found = None;
    let mut matches = Vec::new();
    for remote in remotes {
        let Some(dest) = maps.get(remote).and_then(|map| map.lookup(&full)) else { continue };
        if store.resolve(RefName::new(&dest)?)?.id.is_none() {
            continue;
        }
        // A basename proposes a branch name, not a revision to resolve first.
        if found.is_none() && !matches!(guess, Guess::Worktree { implicit: true, .. }) {
            match revision::resolve::<H>(ctx, short) {
                Ok(_) => return Ok(None),
                Err(e) if revision::is_missing(&e) => (),
                Err(e) => return Err(e),
            }
        }
        if ctx.repo.config.get("checkout.defaultremote") == Some(remote) {
            return Ok(Some(dest));
        }
        matches.push(remote);
        found = Some(dest);
    }
    if matches.len() > 1 {
        let branch = String::from_utf8_lossy(short);
        if !matches!(guess, Guess::Worktree { advice_path: None, .. })
            && crate::advice(&ctx.repo.config, "advice.checkoutambiguousremotebranchname")?
        {
            eprintln!("hint: Branch name '{branch}' appears in multiple remotes:");
            for name in &matches {
                eprintln!("hint:   {}", String::from_utf8_lossy(name));
            }
            if let Guess::Command(cmd) = guess {
                eprintln!("hint: If you meant to check out a remote tracking branch on <remote>,");
                eprintln!("hint: you can do so by fully qualifying the name with the --track option:");
                eprintln!("hint:\nhint:     git {cmd} --track <remote>/{branch}\nhint:");
                eprintln!("hint: If you'd like to always have checkouts of an ambiguous name prefer");
                eprintln!("hint: one remote, e.g. the 'origin' remote, consider setting");
                eprintln!("hint: checkout.defaultRemote=origin in your config.");
            } else if let Guess::Worktree { advice_path: Some(path), .. } = guess {
                let path = path.to_string_lossy();
                eprintln!("hint: If you meant to create a worktree from a remote tracking branch on");
                eprintln!("hint: <remote>, you can do so by:");
                eprintln!("hint:\nhint:     git worktree add -b {branch} {path} <remote>/{branch}\nhint:");
                eprintln!("hint: If you'd like to always prefer some remote, e.g. 'origin',");
                eprintln!("hint: consider setting checkout.defaultRemote=origin in your config.");
            }
        }
        return Err(Error::invalid(format!(
            "'{branch}' matched multiple ({}) remote tracking branches",
            matches.len()
        )));
    }
    Ok(found)
}

fn check_destination<H: HashKind>(store: &dyn RefStore<H>, name: RefName<'_>, id: Id<H>) -> Result<()> {
    if store.resolve(name)?.id != Some(id) {
        return Err(Error::invalid(format!(
            "checkout destination '{}' changed or disappeared",
            String::from_utf8_lossy(name.as_bytes())
        )));
    }
    Ok(())
}

fn apply<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    // A retry can now look clean and bypass switch_with_local entirely.
    if opts.merge
        && let Some(id) = store.resolve(RefName::new(b"CHECKOUT_AUTOSTASH_HEAD")?)?.id
    {
        return Err(crate::stash::Recovery::pending("CHECKOUT_AUTOSTASH_HEAD", id));
    }
    let squash = if !opts.checkout && !opts.merge && opts.bisect.is_none() {
        crate::effects::sequence::SquashSwitch::observe(ctx, &*store)?
    } else {
        None
    };
    let saved =
        check_operation(ctx, &*store, opts.checkout && opts.bisect.is_none(), opts.bisect.is_some(), squash.is_some())?;
    let before = store.read(RefName::new(b"HEAD")?)?;
    let mut old = store.resolve(RefName::new(b"HEAD")?)?;
    if old.name == b"HEAD" && opts.name.is_some() {
        old.id = old.id.filter(|id| !id.is_null());
    }
    let remote = guess(ctx, &*store, &opts)?;
    let opts = if let Some(start) = remote.as_deref() {
        Options { create: opts.name, name: Some(start), ..opts }
    } else {
        opts
    };
    let unborn = old.id.is_none() && opts.name.is_none();
    fori_core::trace::mode(if unborn { "unborn" } else { "branch" });
    if unborn {
        let Some(label) = opts.create else { return Err(Error::invalid("You are on a branch yet to be born")) };
        if label.is_empty() || label.starts_with(b"-") || label == b"HEAD" {
            return Err(Error::invalid("invalid branch name"));
        }
        let full = [b"refs/heads/".as_slice(), label].concat();
        let branch = RefName::new(&full)?;
        if store.resolve(branch)?.id.is_some() {
            return Err(Error::invalid("branch already exists"));
        }
        if !opts.ignore_other_worktrees {
            crate::worktree::check_branch(ctx, &*store, &full, false)?;
        }
        let reason = refs::Replace::SwitchHead(fori_refs::Change::Symbolic(branch));
        let edit = refs::Update::Unconditional { reason }.edit(RefName::new(b"HEAD")?, Follow::NoDeref, b"");
        refs::publish_observed(ctx, &*store, edit, &ctx.repo.config.reflog_ident()?, before.as_ref())?;
        if !opts.quiet {
            eprintln!("Switched to a new branch '{}'", String::from_utf8_lossy(label));
        }
        return Ok(ExitStatus::Success);
    }
    let stay =
        opts.checkout && !opts.detach && opts.create.is_none() && matches!(opts.name, None | Some(b"HEAD" | b"@"));
    let objects = ctx.objects::<H>()?;
    let mut target = if stay {
        Destination {
            id: commit_target(
                &objects,
                old.id.ok_or_else(|| Error::invalid("You are on a branch yet to be born"))?,
                b"HEAD",
            )?,
            branch: None,
            label: b"HEAD".to_vec(),
            start: b"HEAD".to_vec(),
            existing: None,
        }
    } else {
        resolve(ctx, &*store, &opts, &old, &objects)?
    };
    let mut scratch = Vec::new();
    let mut cancel = Vec::new();
    if opts.checkout && opts.bisect.is_none() {
        for name in [b"CHERRY_PICK_HEAD".as_slice(), b"REVERT_HEAD"] {
            let name = RefName::new(name)?;
            if let Some(id) = store.resolve(name)?.id {
                cancel.push(fori_refs::Edit {
                    name,
                    expected: fori_refs::Expected::Id(id),
                    follow: Follow::NoDeref,
                    change: fori_refs::Change::Delete,
                    message: b"",
                });
            }
        }
    }
    let from = old.id.map(|id| revision::tree(&objects, id, &mut scratch)).transpose()?;
    // Keep the verified destination commit in scratch for detached diagnostics.
    let to = if opts.orphan && !opts.checkout {
        target.id = Id::null();
        hash_object::<H>(ObjectKind::Tree, b"")?
    } else if let Some(tree) = from.filter(|_| old.id == Some(target.id)) {
        tree
    } else {
        revision::tree(&objects, target.id, &mut scratch)?
    };
    let tracking = if opts.create.is_some() && !opts.orphan {
        // A resolved merge base is a commit, never a tracking branch.
        if target.start.windows(3).any(|w| w == b"...") {
            tracking::plan::<H>(ctx, &target.label, target.id.hex().as_bytes(), opts.track)?
        } else {
            tracking::plan::<H>(ctx, &target.label, &target.start, opts.track)?
        }
    } else {
        None
    };
    let committer = ctx.repo.config.reflog_ident()?;
    refs::log_policy(ctx)?;
    let mut messages = if stay {
        detached::Messages::default()
    } else {
        detached::prepare(ctx, &objects, &*store, &old, &target, &opts, &scratch)?
    };
    let mut tracking_report = Vec::new();
    let destination = if stay { Some(old.name.as_slice()) } else { target.branch.as_deref() };
    if !opts.quiet
        && !opts.detach
        && !opts.orphan
        && opts.create.is_none()
        && let Some(name) = destination.and_then(|r| r.strip_prefix(b"refs/heads/"))
    {
        crate::status::long::tracking(ctx, &objects, name, target.id, true, false, &mut tracking_report)?;
    }
    let operation = if opts.force {
        Operation::ForceCheckout
    } else if opts.discard {
        Operation::DiscardChanges
    } else {
        Operation::Checkout
    };
    let mut changes = Vec::new();
    let report = !opts.quiet && !opts.discard && (!opts.orphan || opts.checkout);
    // A branch created from implicit HEAD by switch (or plain checkout -b)
    // skips merge_working_tree altogether. Even -f must not discard edits,
    // lock the index, clear REUC, or recompute the cache tree in this case.
    let do_merge = !opts.plain_create || opts.create.is_none() || opts.name.is_some() || opts.orphan;
    let mut retry = Retry::None;
    let mut conflict = false;
    let verify =
        target.branch.as_deref().filter(|_| !opts.orphan).map(RefName::new).transpose()?.map(|name| fori_refs::Edit {
            name,
            expected: fori_refs::Expected::Id(target.id),
            follow: Follow::Dereference,
            change: fori_refs::Change::Verify,
            message: b"",
        });
    // A verification-only reservation must not add a branch update to the hook.
    let reserve = |edit| {
        store.prepare(fori_refs::Transaction {
            edits: std::slice::from_ref(edit),
            committer: &committer,
            logs: fori_refs::LogPolicy::Existing,
            hook: None,
        })
    };
    // Files locks are closed during prepare. A verify-only table transaction
    // still owns an open list lock; abort would silently discard close errors.
    let release = |guard: fori_refs::PreparedUpdate<'_>| match guard {
        fori_refs::PreparedUpdate::Table(table) => table.commit(),
        fori_refs::PreparedUpdate::Files(files) => {
            files.abort();
            Ok(())
        }
    };
    let check = || {
        if let Some(squash) = &squash {
            squash.check(ctx, &*store)?;
        }
        if opts.create.is_none()
            && let Some(edit) = &verify
        {
            check_destination(&*store, edit.name, target.id)?;
            release(reserve(edit)?)?;
        }
        if let Some(reconnected) = opts.reconnected {
            reconnected(&ctx.repo)?;
        }
        Ok(())
    };
    let mut unresolved = None;
    let extra = Extras {
        unresolved: Some(&mut unresolved),
        recursion: if opts.bisect == Some(Bisect::Preview) {
            Some(nested::Phase::CheckLocal)
        } else {
            opts.recurse.then_some(nested::Phase::Root)
        },
        stash: None,
        overlay: None,
        changes: report.then_some(&mut changes),
        destination: Some((target.id, target.branch.as_deref())),
        clone_from: None,
        verify: if (opts.create.is_none() && verify.is_some()) || opts.reconnected.is_some() || squash.is_some() {
            Some(&check)
        } else {
            None
        },
        retry: opts.merge.then_some(&mut retry),
        preserve_ignored: opts.preserve_ignored && !opts.force,
        recover_inputs: opts.reconnected.is_some(),
        dry_run: false,
    };
    if do_merge && !install(ctx, &objects, from, to, operation, true, extra)? {
        if let Some(index) = unresolved {
            crate::stage::needs_merge(ctx.out, &index)?;
            eprintln!("error: you need to resolve your current index first");
            // A conflicted retry may have saved the edit and cleared its marker before HEAD failed.
            if opts.merge && store.resolve(RefName::new(b"refs/stash")?)?.id.is_some() {
                eprintln!("Check 'git stash list' for changes saved by an earlier checkout.");
            }
            return Ok(ExitStatus::Failure);
        }
        let Some(base) = from.filter(|_| retry != Retry::None) else {
            return Ok(if opts.discard { ExitStatus::Fatal } else { ExitStatus::Failure });
        };
        let short;
        let label = if old.name == b"HEAD"
            && let Some(id) = old.id
        {
            let hex = id.hex();
            short = revision::abbreviated(&objects, id, &hex, revision::minimum(&ctx.repo.config, &objects)?)?.to_vec();
            &short
        } else {
            old.name.strip_prefix(b"refs/heads/").unwrap_or(&old.name)
        };
        let mut options = crate::merge::settings(&ctx.repo.config)?;
        options.labels = [label, target.label.as_slice(), b"local".as_slice()];
        if let Some(style) = opts.style {
            options.style = style;
        }
        let ignored = if opts.preserve_ignored { Ignored::Preserve } else { Ignored::Overwrite };
        let reset = (retry == Retry::Merge).then_some(ignored);
        let Some(unmerged) = crate::stash::switch_with_local(ctx, &*store, &objects, base, to, options, reset)? else {
            return Ok(ExitStatus::Failure);
        };
        conflict = unmerged;
        if unmerged && old.name == b"HEAD" {
            // The recovery stash can now reach the old detached commit.
            messages = detached::prepare(ctx, &objects, &*store, &old, &target, &opts, &scratch)?;
        }
    } else if opts.bisect == Some(Bisect::Preview) {
        return Ok(ExitStatus::Success);
    } else {
        ctx.out.write_all(&changes).map_err(crate::output_error)?;
    }
    let finish_operation = |ctx: &Context<'_>, conflict| -> Result<()> {
        if !cancel.is_empty()
            && let Err(error) = refs::publish_as(ctx, &*store, &cancel, &committer)
        {
            // HEAD already moved. A foreign pick lock must not prevent journal cleanup.
            if !matches!(error.reason(), fori_core::Reason::Locked(path)
                if path == &ctx.repo.layout.git_dir.join("CHERRY_PICK_HEAD.lock")
                || path == &ctx.repo.layout.git_dir.join("REVERT_HEAD.lock"))
            {
                return Err(error);
            }
            eprintln!("error: {error}");
        }
        if let Some(squash) = &squash {
            squash.finish(ctx, &*store, &committer)?;
        } else {
            clear_after_switch(ctx, &*store, &committer, conflict, || Ok(()))?;
        }
        if let Some(saved) = saved {
            saved.save(ctx)?;
        }
        Ok(())
    };
    if stay {
        finish_operation(ctx, false)?;
        ctx.out.write_all(&tracking_report).map_err(crate::output_error)?;
        return post_checkout(ctx, old.id, target.id, true);
    }
    if !messages.previous.is_empty() {
        let _ = std::io::Write::write_all(&mut std::io::stderr(), &messages.previous);
    }
    if conflict && !opts.quiet {
        eprintln!();
    }
    let old_hex = old.id.unwrap_or_else(Id::null).hex();
    let old_label = if old.name == b"HEAD" && old.id.is_none() {
        b"(invalid)".as_slice()
    } else {
        old.name.strip_prefix(b"refs/heads/").unwrap_or(old_hex.as_bytes())
    };
    if let Some(squash) = &squash {
        squash.check(ctx, &*store)?;
    }
    if opts.create.is_some() && !opts.orphan {
        let name = RefName::new(target.branch.as_deref().ok_or_else(|| Error::invalid("missing branch name"))?)?;
        let reason = if target.existing.is_some() { b"branch: Reset to ".as_slice() } else { b"branch: Created from " };
        let message = [reason, &target.start].concat();
        let edit = refs::Update::Observed { target: target.id, expected: target.existing }.edit(
            name,
            Follow::NoDeref,
            &message,
        );
        if opts.create_log {
            refs::publish(ctx, &*store, &[edit], true)?;
        } else {
            refs::publish_as(ctx, &*store, &[edit], &committer)?;
        }
        if let Some(plan) = tracking {
            // A diagnosed config lock does not prevent moving HEAD.
            plan.install_branch(ctx, &target.label, opts.quiet)?;
        }
    }
    let message = [b"checkout: moving from ".as_slice(), old_label, b" to ", &target.label].concat();
    let change = match &target.branch {
        Some(name) => fori_refs::Change::Symbolic(RefName::new(name)?),
        None => fori_refs::Change::Set(target.id),
    };
    let reason = refs::Replace::SwitchHead(change);
    let edit = refs::Update::Unconditional { reason }.edit(RefName::new(b"HEAD")?, Follow::NoDeref, &message);
    let mut guard = None;
    if let Some(verify) = &verify {
        let name = verify.name;
        check_destination(&*store, name, target.id)?;
        // HEAD already locks its own stack, not the linked worktree's common stack.
        let (private, common) = ctx.repo.layout.ref_dirs();
        if name.as_bytes() != old.name
            && (ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files || private != common)
        {
            guard = Some(reserve(verify)?);
        }
        refs::publish_with(ctx, &*store, &[edit], false, || {
            if store.read(edit.name)? != before {
                return Err(Error::invalid("HEAD changed during checkout"));
            }
            check_destination(&*store, name, target.id)
        })?;
    } else {
        refs::publish_observed(ctx, &*store, edit, &committer, before.as_ref())?;
    }
    guard.map(release).transpose().and_then(|_| finish_operation(ctx, conflict)).inspect_err(|_| {
        let hex = target.id.hex();
        let destination = target.branch.as_deref().unwrap_or(hex.as_bytes());
        eprintln!("warning: HEAD was updated to {}; do not retry", String::from_utf8_lossy(destination));
    })?;
    if !opts.quiet {
        let label = String::from_utf8_lossy(&target.label);
        if target.branch.is_none() {
            let _ = std::io::Write::write_all(&mut std::io::stderr(), &messages.current);
        } else if old_label == target.label && opts.replace {
            eprintln!("Reset branch '{label}'");
        } else if opts.create.is_some() && target.existing.is_none() {
            eprintln!("Switched to a new branch '{label}'");
        } else if opts.replace {
            eprintln!("Switched to and reset branch '{label}'");
        } else if old_label == target.label {
            eprintln!("Already on '{label}'");
        } else {
            eprintln!("Switched to branch '{label}'");
        }
    }
    ctx.out.write_all(&tracking_report).map_err(crate::output_error)?;
    if retry == Retry::Merge && !opts.quiet {
        ctx.line(b"The following paths have local changes:")?;
        // The original scan predates autostash application. Report the new
        // worktree, including conflict paths, against the published target.
        let args = [OsString::from("--name-status"), target.id.hex().as_str().into(), "--".into()];
        crate::diff_tree::index(ctx, &args).map_err(|e| match e.reason() {
            fori_core::Reason::Unsupported(reason) => Error::invalid(format!("cannot report local changes: {reason}")),
            _ => e,
        })?;
    }
    post_checkout(ctx, old.id, target.id, true)
}

pub(super) fn post_checkout<H: HashKind>(
    ctx: &Context<'_>,
    old: Option<Id<H>>,
    new: Id<H>,
    branch: bool,
) -> Result<ExitStatus> {
    use crate::effects::hooks::{Hook, Outcome};
    let old = old.unwrap_or_else(Id::null).hex();
    let new = new.hex();
    let outcome = ctx.hook(Hook::PostCheckout(old.as_str(), new.as_str(), branch))?;
    Ok(if outcome == Outcome::Veto { ExitStatus::Failure } else { ExitStatus::Success })
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Operation {
    Switch,
    Clone,
    Integrate,
    ApplyPatch,
    ReadTree,
    UnpackOne,
    UnpackSparseUpdate,
    UnpackTwo,
    UnpackReset,
    Reapply,
    RestoreSaved,
    Discard,
    HardReset,
    Checkout,
    ForceCheckout,
    DiscardChanges,
    StashReset,
    DiscardTracked,
    Keep,
    Merge,
}

pub(super) fn clear_state<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, committer: &[u8]) -> Result<()> {
    clear_after_switch(ctx, store, committer, false, || Ok(()))
}

pub(super) fn clear_after_switch<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    committer: &[u8],
    conflict: bool,
    check: impl FnOnce() -> Result<()>,
) -> Result<()> {
    // sequencer_post_commit_cleanup and remove_merge_branch_state each
    // issue a deletion, even when AUTO_MERGE is missing.
    refs::cleanup_auto_merge(ctx, store, committer)?;
    check()?;
    crate::effects::sequence::after_switch(ctx, conflict)?;
    refs::cleanup_auto_merge(ctx, store, committer)
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Ignored {
    Preserve,
    Overwrite,
}

pub(super) fn fast_forward<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Option<Id<H>>,
    to: Id<H>,
    preserve_ignored: bool,
) -> Result<bool> {
    let ignored = if preserve_ignored { Ignored::Preserve } else { Ignored::Overwrite };
    transition(ctx, objects, from, to, (Operation::Integrate, ignored), true)
}

/// Git builtin/pull.c:pull_into_void calls checkout_fast_forward with
/// overwrite_ignore=0. Protect ignored files in the checkout plan itself.
pub(super) fn initial_pull<H: HashKind>(ctx: &Context<'_>, objects: &ObjectStore<H>, to: Id<H>) -> Result<bool> {
    transition(ctx, objects, None, to, (Operation::Integrate, Ignored::Preserve), false)
}

/// Autostash and am both write the index tree before resetting paths. A
/// successful checkout replaces that cache; on refusal it remains visible.
pub(super) fn restore_saved<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    to: Id<H>,
    operation: Operation,
) -> Result<bool> {
    let image = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if operation == Operation::Merge && image.index.extension(b"sdir").is_some() {
        let head = revision::head::<H>(&ctx.repo.layout)?;
        let commit = head.id.ok_or_else(|| Error::unsupported("unborn sparse am restore"))?;
        let from = revision::tree(objects, commit, &mut Vec::new())?;
        if from != to {
            if image.index.extension(b"REUC").is_some() || image.index.conflicts().next().is_some() {
                return Err(Error::unsupported("sparse am restore with conflict records"));
            }
            let verify = || {
                if !image.unchanged(&ctx.repo.layout.index_file) {
                    return Err(Error::invalid("index changed during am restore"));
                }
                let current = revision::head::<H>(&ctx.repo.layout)?;
                if current.id != head.id || current.name != head.name {
                    return Err(Error::invalid("HEAD changed during am restore"));
                }
                Ok(())
            };
            return install(
                ctx,
                objects,
                Some(from),
                to,
                Operation::RestoreSaved,
                true,
                Extras { verify: Some(&verify), preserve_ignored: true, ..Extras::EMPTY },
            );
        }
    }
    if transition(ctx, objects, None, to, (operation, Ignored::Overwrite), true)? {
        return Ok(true);
    }
    refresh_refused(ctx, objects, image, operation)?;
    Ok(false)
}

pub(super) fn refresh_refused<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    image: crate::stage::Snapshot<H>,
    operation: Operation,
) -> Result<()> {
    if image.index.conflicts().next().is_none()
        && let Some(lock) = LockedIndex::optional(ctx, image)
    {
        let mut updates = Updates::for_image(lock.base());
        // am first runs a same-tree two-way checkout, clearing resolve-undo.
        updates.discard_undo = operation == Operation::Merge;
        let empty = lock.base().index.is_empty();
        let mut checked = lock.check(ctx, updates)?;
        if empty {
            // The empty tree is virtual; do not leave a loose object on refusal.
            checked.prime(ctx, &crate::restore::Leaves::read(&Store(objects), None)?.cache)?;
        } else {
            checked.tree(ctx, objects)?;
        }
        checked.refresh(ctx)?;
    }
    Ok(())
}

pub(super) fn clone_checkout<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    tree: Id<H>,
    verify: &dyn Fn() -> Result<()>,
) -> Result<bool> {
    // Even ignored paths in a previously empty destination belong to another writer.
    install(
        ctx,
        objects,
        None,
        tree,
        Operation::Clone,
        true,
        Extras { preserve_ignored: true, verify: Some(verify), ..Extras::EMPTY },
    )
}

pub(super) fn transition<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Option<Id<H>>,
    to: Id<H>,
    policy: (Operation, Ignored),
    force_write: bool,
) -> Result<bool> {
    transition_with(ctx, objects, from, to, policy, force_write, None)
}

/// Preview a recursive pull against the staged packs without exposing the
/// new tips, FETCH_HEAD or any of the child's new objects.
pub(crate) fn check_pull<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Id<H>,
    to: Id<H>,
    downloads: &nested::Downloads,
) -> Result<()> {
    let extras = Extras { recursion: Some(nested::Phase::Check(0, Some(downloads), b"", None)), ..Extras::EMPTY };
    if !install(ctx, objects, Some(from), to, Operation::Integrate, false, extras)? {
        return Err(Error::invalid("recursive pull would overwrite local changes"));
    }
    Ok(())
}

/// Preview the detached checkout against a private fetch. The recursive
/// check phase validates incoming blobs and rejects filters before publication.
pub(crate) fn check_submodule_update<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Id<H>,
    to: Id<H>,
    force: bool,
) -> Result<()> {
    if !probe_submodule_update(ctx, objects, from, to, force)? {
        return Err(Error::unsupported("submodule fetch with obstructed checkout"));
    }
    Ok(())
}

/// A local obstruction fails just this checkout. Unsupported options still
/// stop planning before the first child moves.
pub(crate) fn probe_submodule_update<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Id<H>,
    to: Id<H>,
    force: bool,
) -> Result<bool> {
    check_operation(ctx, &*refs::store::<H>(ctx)?, false, false, false)?;
    ctx.repo.config.reflog_ident()?;
    refs::log_policy(ctx)?;
    let mut buf = Vec::new();
    let base = revision::tree(objects, from, &mut buf)?;
    let tree = revision::tree(objects, to, &mut buf)?;
    let extras = Extras { recursion: Some(nested::Phase::CheckLocal), destination: Some((to, None)), ..Extras::EMPTY };
    let operation = if force { Operation::Discard } else { Operation::Switch };
    install(ctx, objects, Some(base), tree, operation, true, extras)
}

pub(super) fn unpack_transition<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Option<Id<H>>,
    to: Id<H>,
    operation: Operation,
    (recurse, dry_run): (bool, bool),
    verify: Option<&dyn Fn() -> Result<()>>,
) -> Result<bool> {
    let recursion = recurse.then_some(nested::Phase::Root);
    install(ctx, objects, from, to, operation, true, Extras { recursion, verify, dry_run, ..Extras::EMPTY })
}

pub(super) fn recursive_transition<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Option<Id<H>>,
    to: Id<H>,
    operation: Operation,
) -> Result<bool> {
    install(ctx, objects, from, to, operation, true, Extras { recursion: Some(nested::Phase::Root), ..Extras::EMPTY })
}

/// Filters need the target commit and optional symbolic name, not its
/// attribute tree. Keep both even when no branch switch is requested.
pub(super) fn transition_to_commit<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Option<Id<H>>,
    tree: Id<H>,
    policy: (Operation, Ignored),
    commit: Id<H>,
    branch: Option<&[u8]>,
) -> Result<bool> {
    transition_with_clone(ctx, objects, from, tree, policy, commit, (branch, None))
}

type CloneSource<'a> = (&'a fori_repo::Repository, &'a crate::effects::claim::Claimed);

pub(super) fn transition_with_clone<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Option<Id<H>>,
    tree: Id<H>,
    (operation, ignored): (Operation, Ignored),
    commit: Id<H>,
    (branch, clone_from): (Option<&[u8]>, Option<CloneSource<'_>>),
) -> Result<bool> {
    let extras = Extras {
        destination: Some((commit, branch)),
        preserve_ignored: ignored == Ignored::Preserve,
        clone_from,
        ..Extras::EMPTY
    };
    install(ctx, objects, from, tree, operation, true, extras)
}

pub(super) fn transition_with<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Option<Id<H>>,
    to: Id<H>,
    (operation, ignored): (Operation, Ignored),
    force_write: bool,
    overlay: Option<crate::merge::Overlay<'_, H>>,
) -> Result<bool> {
    let recover_inputs = overlay.as_ref().is_some_and(crate::merge::Overlay::needs_local_inputs);
    install(
        ctx,
        objects,
        from,
        to,
        operation,
        force_write,
        Extras { overlay, recover_inputs, preserve_ignored: ignored == Ignored::Preserve, ..Extras::EMPTY },
    )
}

pub(super) struct Scanned<H: HashKind> {
    pub(super) snapshot: crate::stage::Snapshot<H>,
    pub(super) tracked: Vec<Option<fori_work::FileStat>>,
}

pub(super) struct StashReset<'a, H: HashKind> {
    pub(super) scanned: Option<Scanned<H>>,
    pub(super) verify: crate::stash::VerifyCleanup<'a>,
    pub(super) verify_inputs: Option<crate::stash::VerifyCleanup<'a>>,
}

pub(super) fn protected_transition<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    [from, to]: [Id<H>; 2],
    (operation, ignored): (Operation, Ignored),
    verify: Option<&dyn Fn() -> Result<()>>,
) -> Result<bool> {
    install(
        ctx,
        objects,
        Some(from),
        to,
        operation,
        true,
        Extras { verify, recover_inputs: true, preserve_ignored: ignored == Ignored::Preserve, ..Extras::EMPTY },
    )
}

pub(super) fn discard_captured<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    tree: Id<H>,
    verify: &dyn Fn() -> Result<()>,
) -> Result<bool> {
    let image = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let operation = Operation::DiscardTracked;
    let installed = install(
        ctx,
        objects,
        None,
        tree,
        operation,
        true,
        Extras { verify: Some(verify), recover_inputs: true, ..Extras::EMPTY },
    )?;
    if !installed {
        refresh_refused(ctx, objects, image, operation)?;
    }
    Ok(installed)
}

pub(super) fn discard_stash<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    tree: Id<H>,
    stash: StashReset<'_, H>,
    destination: Option<(Id<H>, Option<&[u8]>)>,
) -> Result<bool> {
    let scanned = stash.scanned.is_some();
    let operation = if scanned { Operation::Discard } else { Operation::StashReset };
    let destination = if scanned { None } else { destination };
    let recover_inputs = stash.verify_inputs.is_some();
    install(
        ctx,
        objects,
        None,
        tree,
        operation,
        true,
        Extras { stash: Some(stash), destination, recover_inputs, ..Extras::EMPTY },
    )
}

#[derive(PartialEq, Eq)]
enum Retry {
    None,
    Merge,
    SaveOnly,
}

struct Extras<'a, H: HashKind> {
    recursion: Option<nested::Phase<'a>>,
    stash: Option<StashReset<'a, H>>,
    overlay: Option<crate::merge::Overlay<'a, H>>,
    changes: Option<&'a mut Vec<u8>>,
    unresolved: Option<&'a mut Option<fori_index::Image<H>>>,
    destination: Option<(Id<H>, Option<&'a [u8]>)>,
    clone_from: Option<CloneSource<'a>>,
    verify: Option<&'a dyn Fn() -> Result<()>>,
    retry: Option<&'a mut Retry>,
    preserve_ignored: bool,
    recover_inputs: bool,
    dry_run: bool,
}

impl<H: HashKind> Extras<'_, H> {
    const EMPTY: Self = Self {
        recursion: None,
        stash: None,
        overlay: None,
        changes: None,
        unresolved: None,
        destination: None,
        clone_from: None,
        verify: None,
        retry: None,
        preserve_ignored: false,
        recover_inputs: false,
        dry_run: false,
    };
}

fn modified_gitlink<H: HashKind>(ctx: &Context<'_>, path: &[u8], target: Id<H>) -> Result<bool> {
    use crate::submodule::children::{Check, Child};
    let cwd = ctx.root()?.join(OsStr::from_bytes(path));
    if !cwd.join(".git").try_exists().map_err(|e| Error::io("inspect submodule", &cwd, e))? {
        return Ok(false);
    }
    let mut child = Child::open(&cwd, ctx.repo.layout.format, &ctx.overrides, Check::Worktree("submodule layout"))?;
    if revision::head::<H>(&child.repo.layout)?.id != Some(target) {
        return Ok(true);
    }
    child.repo.optional_locks = false;
    let mut output = Vec::new();
    let mut child = child.context(cwd, &mut output);
    let status = crate::status::run(&mut child, &["--porcelain".into(), "--untracked-files=no".into()])?;
    Ok(status != ExitStatus::Success || !output.is_empty())
}

fn install<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Option<Id<H>>,
    to: Id<H>,
    operation: Operation,
    force_write: bool,
    extra: Extras<'_, H>,
) -> Result<bool> {
    install_checked(ctx, objects, from, to, (operation, force_write), extra, None)
}

struct Forward<'a> {
    index: &'a [u8],
    original: &'a dyn Fn() -> Result<()>,
}

/// A sparse fast-forward must finish checking the worktree and skip bits
/// before the merge publishes ORIG_HEAD. Use the same plan for execution.
pub(super) fn sparse_forward<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    trees: [Id<H>; 2],
    commit: Id<H>,
    ignored: Ignored,
    index: &fori_index::Image<H>,
    original: &dyn Fn() -> Result<()>,
) -> Result<bool> {
    let extra =
        Extras { destination: Some((commit, None)), preserve_ignored: ignored == Ignored::Preserve, ..Extras::EMPTY };
    let [old, target] = trees;
    let forward = Forward { index: index.original_bytes(), original };
    install_checked(ctx, objects, Some(old), target, (Operation::Integrate, true), extra, Some(forward))
}

fn install_checked<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    from: Option<Id<H>>,
    to: Id<H>,
    (operation, force_write): (Operation, bool),
    Extras {
        recursion,
        overlay,
        mut changes,
        unresolved,
        destination: branch,
        clone_from,
        verify,
        retry,
        preserve_ignored,
        recover_inputs,
        stash,
        dry_run,
    }: Extras<'_, H>,
    forward: Option<Forward<'_>>,
) -> Result<bool> {
    // Applying a clean mail updates only the affected entries. Unlike a
    // fresh merge it keeps undo stages saved by an earlier resolution.
    let preserve_undo = operation == Operation::ApplyPatch;
    let (observed, stash_check, stash_inputs) = match stash {
        Some(stash) => (stash.scanned, Some(stash.verify), stash.verify_inputs),
        None => (None, None, None),
    };
    // Internal replay and nested checkouts have separate recovery receipts.
    let sparse_update = operation == Operation::UnpackSparseUpdate;
    let read_tree = sparse_update
        || matches!(
            operation,
            Operation::UnpackOne | Operation::UnpackTwo | Operation::UnpackReset | Operation::Reapply
        );
    let unpack = recursion.is_none() && read_tree;
    let standalone = unpack
        || stash_check.is_some()
        || recursion.is_none()
            && (recover_inputs
                || matches!(
                    operation,
                    Operation::HardReset | Operation::Checkout | Operation::ForceCheckout | Operation::DiscardChanges
                ));
    let branch_checkout =
        standalone && matches!(operation, Operation::Checkout | Operation::ForceCheckout | Operation::DiscardChanges);
    let hard_reset = matches!(operation, Operation::HardReset | Operation::StashReset);
    let reset_backups = operation == Operation::HardReset && recursion.is_none();
    let restore_saved = operation == Operation::RestoreSaved;
    let read_patterns = operation == Operation::Reapply || sparse_update || restore_saved;
    let retain_restored = hard_reset || observed.is_some();
    let operation = match operation {
        Operation::ApplyPatch => Operation::Integrate,
        Operation::HardReset | Operation::StashReset | Operation::ForceCheckout | Operation::UnpackReset => {
            Operation::Discard
        }
        Operation::UnpackTwo => Operation::ReadTree,
        Operation::Checkout => Operation::Switch,
        Operation::DiscardChanges => Operation::DiscardTracked,
        Operation::UnpackOne | Operation::UnpackSparseUpdate | Operation::Reapply | Operation::RestoreSaved => {
            Operation::Merge
        }
        other => other,
    };
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let force = operation == Operation::Discard;
    let discard = force || operation == Operation::DiscardTracked;
    // Unlike branch checkout, reset and read-tree do not refresh the
    // index before unpacking. Only a racy stat match warrants rehashing.
    let unrefreshed = matches!(operation, Operation::Keep | Operation::Merge | Operation::ReadTree);
    let work = Worktree::open(ctx.root()?, &ctx.repo.config)?;
    let work = if operation == Operation::Clone { work.for_clone() } else { work };
    let sparse_checkout = ctx.repo.config.boolean("core.sparsecheckout", false)?;
    let unpack_rules = if unpack && sparse_checkout && !read_patterns {
        Some(crate::sparse_checkout::Rules::load(&ctx.repo)?)
    } else {
        None
    };
    if sparse_checkout
        && forward.is_none()
        && (observed.is_some()
            || match operation {
                Operation::Integrate => from.is_none() || overlay.as_ref().is_some_and(|o| !o.installed()),
                Operation::Clone
                | Operation::Switch
                | Operation::Discard
                | Operation::DiscardTracked
                | Operation::Merge
                | Operation::Keep => overlay.is_some(),
                Operation::ReadTree => recursion.is_none() || overlay.is_some(),
                _ => true,
            })
    {
        return Err(Error::unsupported("sparse checkout operation"));
    }
    let empty_tree = hash_object::<H>(ObjectKind::Tree, b"")?;
    let destination = (to != empty_tree).then_some(to);
    // A treeless clone needs the incoming tree before even the sparse path walk.
    // Never send unpublished overlay IDs to the remote.
    // Only the child verification pass may contact its promisor. Never start a
    // download after another child has already changed its index or HEAD.
    let local_child = if recursion.is_some() && crate::submodule::children::partial(&ctx.repo) {
        match recursion {
            Some(nested::Phase::Check(1.., None, ..)) => false,
            Some(nested::Phase::Apply(1.., None, _)) => true,
            _ => return Err(Error::unsupported("recursive partial checkout")),
        }
    } else {
        false
    };
    let refreshed = if !dry_run && !local_child && overlay.is_none() && operation != Operation::Integrate {
        checkout_index::promised(ctx, objects, || Ok(destination.into_iter().collect()))?
    } else {
        None
    };
    let objects = refreshed.as_ref().unwrap_or(objects);
    let reapply = sparse_checkout && operation == Operation::Merge && from.is_none() && branch.is_none();
    let mut had_sparse_dirs = false;
    let mut physical_target = None;
    let (snapshot, observed, collapsed) = match observed {
        Some(scanned) => (scanned.snapshot, Some(scanned.tracked), false),
        None if reapply => (crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?, None, false),
        None if sparse_checkout => {
            let physical = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
            had_sparse_dirs = physical.index.has_sparse_directories();
            if physical.index.extension(b"sdir").is_some() {
                // An excluded directory can carry staged work. Replace it as
                // one row only when the old tree still describes the index.
                let clean_switch = matches!(operation, Operation::Switch | Operation::Keep)
                    && physical
                        .index
                        .cache_tree()?
                        .and_then(|t| t.valid)
                        .is_some_and(|(n, id)| n == physical.index.len() && Some(id) == from);
                if discard
                    || clean_switch
                    || operation == Operation::Integrate
                    || operation == Operation::Merge && branch.is_some() && physical.index.conflicts().len() == 0
                {
                    let patterns = unpack_rules.as_ref().map(|(_, patterns)| patterns.as_slice());
                    physical_target = sparse::target(ctx, objects, &work, &physical, to, patterns)?;
                }
                if forward.is_some() && physical_target.is_none() {
                    return Err(Error::unsupported("fast-forward changes sparse index boundaries"));
                }
            }
            let (snapshot, collapsed) = if physical_target.is_some() {
                (physical, false)
            } else {
                crate::sparse_checkout::expand_snapshot(ctx, physical)?
            };
            // A new linked worktree inherits the sparse settings, but has
            // no index yet from which to infer the requested physical form.
            let initial = force
                && snapshot.metadata.is_none()
                && ctx.repo.config.boolean("index.sparse", false)?
                && ctx.repo.config.boolean("core.sparsecheckoutcone", false)?
                && !ctx.repo.config.boolean("core.splitindex", false)?;
            (snapshot, None, collapsed || initial)
        }
        None => (crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?, None, false),
    };
    let base = &snapshot;
    // A caller may have planned against an older index before running a hook.
    // Check before planning against this image and again under the reservation.
    if read_tree && let Some(verify) = verify {
        verify()?;
    }
    if forward.as_ref().is_some_and(|f| collapsed || base.index.original_bytes() != f.index) {
        return Err(Error::invalid("index changed before sparse fast-forward"));
    }
    let unmerged = base.index.conflicts().len() > 0;
    if collapsed && overlay.is_some() {
        return Err(Error::unsupported("merge overlay with collapsed sparse index"));
    }
    let merge_reset =
        operation == Operation::Merge && branch.is_some() && !collapsed && base.index.extension(b"sdir").is_none();
    if unmerged
        && !discard
        && let Some(unresolved) = unresolved
    {
        *unresolved = Some(snapshot.index);
        return Ok(false);
    }
    if unmerged && sparse_checkout && !merge_reset && !(force && physical_target.is_some()) {
        return Err(Error::unsupported("unmerged sparse checkout"));
    }
    // A one-tree read can reapply changed patterns to the same staged
    // tree. Replacing staged paths also needs unpack-trees conflict checks.
    let trees = Store(objects).materialize(ctx)?;
    let sparse_unpack_update = sparse_update && base.index.extension(b"sdir").is_none();
    if reapply && !sparse_unpack_update {
        fori_diff::staged(&trees, Some(to), &base.index, fori_diff::Intent::Show, |_| {
            Err(Error::unsupported("sparse read-tree with index changes"))
        })?;
    }
    // Parsing patterns can warn about a cone fallback. Refuse unsupported
    // unmerged transitions before emitting that diagnostic.
    let (sparse_rules, patterns) = if read_patterns {
        let (rules, patterns) = crate::sparse_checkout::Rules::load(&ctx.repo)?;
        if restore_saved {
            // am's two-way rewind is equivalent to a one-tree checkout only
            // when HEAD still describes the index and excluded trees agree.
            if !collapsed
                || !trees.can_skip_subtrees()
                || ctx.repo.config.raw("core.fsmonitor").is_some()
                || !ctx.repo.config.boolean("core.sparsecheckoutcone", false)?
            {
                return Err(Error::unsupported("sparse am restore with incompatible index"));
            }
            crate::merge::preflight::sparse_merge(ctx, &base.index)?;
            fori_diff::staged(&trees, from, &base.index, fori_diff::Intent::Show, |_| {
                Err(Error::unsupported("sparse am restore with staged changes"))
            })?;
            fori_diff::staged(&trees, destination, &base.index, fori_diff::Intent::Show, |change| {
                if !rules.includes(change.path)
                    || change
                        .before
                        .into_iter()
                        .chain(change.after)
                        .any(|item| !matches!(item.mode, 0o100644 | 0o100755))
                {
                    return Err(Error::unsupported("sparse am restore outside the cone or with special files"));
                }
                Ok(())
            })?;
            if had_sparse_dirs && crate::sparse_checkout::advise_expansion(ctx)? {
                crate::sparse_checkout::expansion_advice(ctx);
            }
        } else if base.index.extension(b"sdir").is_some() {
            if !trees.can_skip_subtrees() {
                return Err(Error::unsupported("sparse read-tree with replacements"));
            }
            physical_target = Some((sparse::reapply(ctx, &work, base, &rules)?, Updates::for_image(base)));
        }
        (Some(rules), Some(patterns))
    } else if reapply && base.index.extension(b"sdir").is_some() {
        return Err(Error::unsupported("read-tree update with collapsed sparse directories"));
    } else if let Some((rules, patterns)) = unpack_rules {
        (Some(rules), Some(patterns))
    } else if recursion.is_some() {
        crate::sparse_checkout::Rules::snapshot(&ctx.repo)?.unzip()
    } else {
        (crate::sparse_checkout::Rules::open(ctx)?, None)
    };
    if unmerged && !discard && operation != Operation::Merge {
        return Err(Error::unsupported("unmerged checkout"));
    }
    if let Some(overlay) = &overlay {
        overlay.check(&trees, &base.index)?;
    }
    let (hfs, ntfs) = checkout_index::protection(ctx)?;
    // With a matching cache-tree the index *is* the old tree. The cached
    // comparison skips equal subtrees and only retains differing names.
    let mut nested = match recursion {
        None | Some(nested::Phase::CheckLocal) => None,
        Some(phase) => Some(nested::Batch::new(ctx, base, phase, force)?),
    };
    if let Some(batch) = &mut nested {
        batch.incoming(ctx, objects, destination)?;
    }
    // Git opens the root even when the cache matches, but can reuse unchanged child directories.
    let unchanged_root = trees.resolve(to)? == to;
    let incremental = recursion.is_none()
        && !unmerged
        && sparse_rules.is_none()
        // Without conflicts an installed merge is an ordinary stored tree: every path outside the diff is kept.
        && overlay.as_ref().is_none_or(|o| o.installed() && o.conflict_free())
        && base.index.extension(b"sdir").is_none()
        && base.index.cache_tree()?.and_then(|root| root.valid).is_some_and(|(n, id)| {
            n == base.index.len()
                && (Some(id) == from || discard)
                && (trees.can_skip_subtrees() || id == to && unchanged_root)
        });
    // A missing subtree is diagnosed by unpack-trees, not by the later blob checkout.
    let tree_error = |error: Error| match error.reason() {
        fori_core::Reason::Missing(id) if branch.is_some() && id.as_bytes() != to.hex().as_bytes() => {
            Error::invalid(format!("unable to read tree ({id})"))
        }
        _ => error,
    };
    let physical = physical_target.is_some();
    let mut updates = Updates::for_image(base);
    let (old, target) = if let Some((target, edits)) = physical_target {
        updates = edits;
        (Leaves::explicit(&trees, from.filter(|_| !discard), &base.index)?, target)
    } else if incremental {
        let mut old = Leaves::default();
        let mut target = Leaves::default();
        fori_diff::staged(&trees, destination, &base.index, fori_diff::Intent::Show, |change| {
            if let Some(item) = change.after {
                old.push(change.path, item);
            }
            if let Some(item) = change.before {
                target.push(change.path, item);
            }
            Ok(())
        })
        .map_err(tree_error)?;
        (old, target)
    } else {
        (
            Leaves::read(&trees, from.filter(|id| *id != empty_tree))?,
            match &overlay {
                Some(overlay) => overlay.target(&trees, destination)?,
                None => Leaves::read(&trees, destination).map_err(tree_error)?,
            },
        )
    };
    let scan = match observed {
        Some(tracked) => Some(tracked),
        None if discard || changes.is_some() => {
            Some(fori_work::scan(&ctx.repo, &base.index, fori_work::Untracked::No)?.tracked)
        }
        None => None,
    };
    let mode = if discard { Mode::Discard } else { Mode::Protect { overwrite_ignored: !preserve_ignored } };
    let policy = crate::effects::index::policy(ctx)?;
    let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
    let mut data = Vec::new();
    let mut cleaner = None;
    // Clean, stat-matching checkouts do not need a second attribute stack.
    let mut content_id = |path: &[u8], file: &fori_work::FileStat, plain_only: bool| -> Result<Option<Id<H>>> {
        let reader = match &mut cleaner {
            Some(reader) => reader,
            None => {
                let blobs = checkout_index::blobs(objects, "expected blob");
                cleaner.insert(fori_work::Cleaner::with_blobs(&ctx.repo, &base.index, blobs)?)
            }
        };
        if plain_only && reader.would_convert(path)? {
            return Ok(None);
        }
        data.clear();
        reader.read(path, file, &mut data)?;
        hash_object::<H>(ObjectKind::Blob, &data).map(Some)
    };
    let mut slots = base.index.slots();
    let mut current = slots.next();
    let mut cached = current.map(|slot| base.index.entry(slot)).transpose()?;
    let (mut left, mut right) = (0usize, 0usize);
    let mut paths = Vec::new();
    let mut observed_files = Vec::new();
    let mut missing = Vec::new();
    let mut probe =
        work.candidates(nested.is_none() && !ctx.repo.config.entries().any(|(_, k, _)| k.starts_with(b"filter.")));
    let mut expanded_on_disk = false;
    let mut keep_expanded = Vec::new();
    let mut warn_removed = Vec::new();
    let mut already_present = Vec::new();
    let mut dirty_outside = Vec::new();
    let mut retained_gitlinks = Vec::new();
    let mut covered = Vec::new();
    let mut manual_skip = Vec::new();
    let mut displaced = Vec::new();
    let mut obstructions = Vec::new();
    let mut blocked = Vec::new();
    let mut untracked_removals = Vec::new();
    let mut directories = std::collections::BTreeSet::new();
    let mut parents = std::collections::BTreeMap::new();
    let ignore_case = ctx.repo.config.boolean("core.ignorecase", false)?;
    let mut prime = true;
    let report_change = |out: &mut Vec<u8>, path: &[u8], next: Option<Item<H>>, actual: Option<Item<H>>| {
        if actual != next {
            out.push(match (next, actual) {
                (None, _) => b'A',
                (_, None) => b'D',
                (Some(a), Some(b)) if (a.mode ^ b.mode) & 0o170000 != 0 => b'T',
                _ => b'M',
            });
            out.push(b'\t');
            fori_diff::quote_path(out, path, high);
            out.push(b'\n');
        }
    };
    let mut rules = None;
    let mut exclusions = std::collections::BTreeMap::new();
    let mut is_ignored = |name: RepoPath<'_>, directory: bool| -> Result<bool> {
        let global = match &rules {
            Some(global) => global,
            None => rules.insert(fori_repo::Ignore::open(&ctx.repo)?),
        };
        let ignored = work.ignored(global, name, directory)?;
        if ignored && standalone {
            exclusions.insert(name.as_bytes().to_vec(), directory);
        }
        Ok(ignored)
    };
    loop {
        let before = old.get(left)?;
        let after = target.get(right)?;
        let Some(path) = [before.map(|e| e.0), after.map(|e| e.0), cached.map(|e| e.path)].into_iter().flatten().min()
        else {
            break;
        };
        let prior = before.filter(|e| e.0 == path).map(|e| e.1);
        let next = after.filter(|e| e.0 == path).map(|e| e.1);
        // The index writer cannot encode null entries, even when the
        // caller explicitly allows them. Reject before touching the tree.
        if next.is_some_and(|item| item.id.is_null()) {
            return Err(Error::unsupported("checkout of a null object id"));
        }
        if prior.is_some() {
            left = left.saturating_add(1);
        }
        if next.is_some() {
            right = right.saturating_add(1);
        }
        let entry = cached.filter(|e| e.path == path);
        let position = current;
        if let Some(entry) = entry.filter(|entry| entry.flags.intent_to_add)
            && matches!(operation, Operation::Switch | Operation::Checkout)
            && !force
            && !discard
            && !incremental
            && sparse_rules.is_none()
            && prior.is_none()
            && next.is_none()
            && !path.contains(&b'/')
            && target.first_descendant(path)?.is_none()
        {
            // Neither tree names this file. Leave both the index intent and
            // the worktree alone across a non-forcing branch change.
            prime = false;
            if let Some(out) = changes.as_deref_mut()
                && work.stat(RepoPath::new(path)?)?.is_some_and(|file| file.mode & 0o170000 != 0o040000)
            {
                report_change(out, path, None, Some(Item { id: entry.id, mode: entry.mode }));
            }
            current = slots.next();
            cached = current.map(|slot| base.index.entry(slot)).transpose()?;
            continue;
        }
        if let Some(entry) = entry {
            // A one-tree merge still verifies manually skipped files being
            // replaced or removed. Missing paths may be checked out again.
            if (entry.flags.skip_worktree && sparse_rules.is_none() && operation != Operation::Merge && !force)
                || (entry.flags.intent_to_add
                    && !(force
                        && next.is_none()
                        && !entry.flags.skip_worktree
                        && !incremental
                        && sparse_rules.as_ref().is_none_or(|rules| !rules.includes(path))))
                || entry.flags.assume_valid
            {
                return Err(Error::unsupported("checkout special index flags"));
            }
            if entry.flags.skip_worktree && sparse_rules.is_none() {
                manual_skip.push(path);
            }
            // Discard all stages of a conflicted path together. Its stat
            // cannot prove that the working file is the desired stage zero.
            while cached.is_some_and(|e| e.path == path) {
                current = slots.next();
                cached = current.map(|slot| base.index.entry(slot)).transpose()?;
            }
        }
        if physical && entry.is_some_and(|e| e.mode == fori_diff::DIRECTORY) {
            continue;
        }
        let unchanged = incremental && prior.is_none() && next.is_none();
        let observed = if let (Some(scan), Some(slot), Some(e)) = (&scan, position, entry) {
            let file = *scan.get(slot.index()).ok_or_else(|| Error::invalid("missing switch stat"))?;
            if unchanged
                && file.is_some_and(|f| {
                    e.stat.compare(e.mode, &f.stat, f.mode, policy, e.id == empty, false) == Comparison::Clean
                })
                && !e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds)
            {
                continue;
            }
            Some(file)
        } else if unchanged {
            continue;
        } else {
            None
        };
        let next = if unchanged { entry.map(|e| Item { id: e.id, mode: e.mode }) } else { next };
        let mut prior = if unchanged { next } else { prior };
        if !incremental && next.is_some_and(|item| item.mode == 0o160000) && target.first_descendant(path)?.is_some() {
            return Err(Error::corrupt("duplicate gitlink and directory in checkout target"));
        }
        // A malformed old tree can list a gitlink and a subtree under
        // the same name. When the index holds the gitlink, the subtree
        // was never checked out. Its children are not staged deletions.
        // Only the old side is shadowed; normal obstruction checks still
        // protect populated submodules and the incoming paths.
        if !incremental
            && entry.is_none()
            && prior.is_some()
            && path.iter().enumerate().any(|(i, b)| {
                *b == b'/'
                    && path.get(..i).is_some_and(|parent| {
                        paths
                            .binary_search_by(|s: &PathState<'_, H>| s.path.as_bytes().cmp(parent))
                            .ok()
                            .and_then(|pos| paths.get(pos))
                            .is_some_and(|s| {
                                s.target.is_none()
                                    && s.index.is_some_and(|v| v.mode == 0o160000)
                                    && matches!(s.trees, Trees::Two {old, ..} if old == s.index)
                            })
                    })
            })
        {
            prior = None;
        }
        let trees = if discard || operation == Operation::Merge {
            Trees::One
        } else {
            Trees::Two { old: prior, initial: base.metadata.is_none() }
        };
        // repo_read_index_unmerged represents all stages by a stage-zero
        // placeholder that can never match the requested blob.
        let index = entry.map(|e| Item { id: if e.stage == 0 { e.id } else { Id::null() }, mode: e.mode });
        let mut state =
            PathState { path: RepoPath::checked(path, hfs, ntfs)?, trees, index, target: next, disk: Disk::Missing };
        if next.is_some_and(|item| item.mode == 0o120000) {
            state.path.check_symlink(hfs, ntfs)?;
        }
        // A staged deletion absent from the destination has nothing to reset.
        // An incoming child still checks its own parent obstruction below.
        if operation == Operation::DiscardTracked && index.is_none() && next.is_none() {
            continue;
        }
        if force && sparse_rules.is_none() && index == next && entry.is_some_and(|e| e.flags.skip_worktree) {
            continue;
        }
        if let Some(rules) = &sparse_rules {
            let gitlink = next.or(index).is_some_and(|item| item.mode == 0o160000);
            // A conflicted file must be available for resolution even when
            // the clean version would have been skipped.
            let conflict = operation == Operation::Integrate && overlay.as_ref().is_some_and(|o| o.replaces(path))
                || merge_reset && entry.is_some_and(|e| e.stage != 0);
            let excluded = !conflict && !rules.includes_entry(path, gitlink);
            if gitlink
                && index == next
                && !collapsed
                && recursion.is_none()
                && let Some(e) = entry
                && (excluded || e.flags.skip_worktree)
                && work.stat(state.path)?.is_some_and(|file| file.mode & 0o170000 == 0o040000)
                && !work.vacant_after(state.path, |_| false)?
            {
                // An unchanged populated submodule is not a tracked file to
                // unlink. Only its superproject skip bit follows the patterns.
                if e.flags.skip_worktree != excluded {
                    let flags = fori_index::Flags { skip_worktree: excluded, ..e.flags };
                    updates.push(path, Action::Stage(0, e.id, e.mode, e.stat, flags));
                    updates.updated_skipworktree = true;
                }
                if excluded {
                    retained_gitlinks.push(path);
                }
                continue;
            }
            // A sparse checkout may encounter an already populated new path.
            // Only adopt identical plain files; never overwrite untracked bytes.
            if !excluded
                && !collapsed
                && operation == Operation::Switch
                && prior.is_none()
                && entry.is_none()
                && !ctx.repo.config.boolean("core.sparsecheckoutcone", false)?
                && let Some(item) = next.filter(|i| i.mode & 0o170000 == 0o100000)
                && work.blocker(state.path)?.is_none()
                && let Some(file) = probe(state.path)?
                && file.mode & 0o170000 == 0o100000
                && crate::effects::index::mode(&file, Some(item.mode), policy)? == item.mode
                && content_id(path, &file, true)? == Some(item.id)
            {
                already_present.push(path.to_vec());
                updates.push(path, Action::Stage(0, item.id, item.mode, file.stat, Default::default()));
                continue;
            }
            if !excluded && entry.is_some_and(|e| e.flags.skip_worktree) {
                if (force || sparse_unpack_update) && !gitlink && next.is_none() && work.stat(state.path)?.is_none() {
                    updates.push(path, Action::Remove);
                    continue;
                }
                let actual = work.stat(state.path)?;
                if read_patterns
                    && let Some(e) = entry
                    && actual.is_some_and(|f| f.mode & 0o170000 == 0o100000)
                    && e.mode & 0o170000 == 0o100000
                    && index == next
                {
                    // Reappearing tracked files are local work, not checkout destinations.
                    let flags = fori_index::Flags { skip_worktree: false, ..e.flags };
                    updates.push(path, Action::Stage(0, e.id, e.mode, e.stat, flags));
                    updates.updated_skipworktree = true;
                    continue;
                }
                if gitlink || !conflict && index != next && !sparse_unpack_update || actual.is_some() {
                    return Err(Error::unsupported("sparse checkout with stale skip bits"));
                }
                if read_patterns {
                    missing.push(state.path);
                }
                // Write the skipped file even when both trees have the same blob.
                state.trees = Trees::One;
                state.index = None;
                paths.push(state);
                updates.updated_skipworktree = true;
                continue;
            }
            if excluded {
                if force && had_sparse_dirs && entry.is_some_and(|e| !e.flags.skip_worktree) && index != next {
                    keep_expanded.push(path.to_vec());
                }
                // An excluded child behind a file is absent. The parent has its
                // own checkout decision; never displace it to inspect the child.
                let actual = match probe(state.path) {
                    Err(e)
                        if matches!(e.reason(), fori_core::Reason::Io { source, .. } if source.kind() == std::io::ErrorKind::NotADirectory)
                            && work.blocker(state.path)?.is_some() =>
                    {
                        None
                    }
                    result => result?,
                };
                let change = state.decide(Mode::IndexOnly);
                if matches!(change, Ok(Change::Keep)) {
                    prime &= index == next;
                    if let Some(out) = changes.as_deref_mut() {
                        report_change(out, path, next, index);
                    }
                }
                // A directory at an excluded file name belongs to its children.
                // Never schedule a recursive removal for the parent.
                if let Some(file) = actual.filter(|f| {
                    entry.is_some() || f.mode & 0o170000 != 0o040000 || base.index.directory(path).is_empty()
                }) {
                    let Some(e) = entry else {
                        if sparse_unpack_update
                            && file.mode & 0o170000 == 0o100000
                            && let Some(item) = next.filter(|item| item.mode & 0o170000 == 0o100000)
                        {
                            // Record the excluded row, but leave its private worktree file in place.
                            let flags = fori_index::Flags { skip_worktree: true, ..Default::default() };
                            updates.push(path, Action::Stage(0, item.id, item.mode, Default::default(), flags));
                            continue;
                        }
                        return Err(Error::unsupported("materialized sparse path"));
                    };
                    if read_patterns
                        && !gitlink
                        && index == next
                        && matches!(file.mode & 0o170000, 0o100000 | 0o120000)
                        && e.stat.compare(e.mode, &file.stat, file.mode, policy, e.id == empty, false)
                            != Comparison::Clean
                    {
                        // unpack-trees keeps dirty leaves in the cone while updating clean siblings.
                        warn_removed.push(path.to_vec());
                        if e.flags.skip_worktree {
                            let flags = fori_index::Flags { skip_worktree: false, ..e.flags };
                            updates.push(path, Action::Stage(0, e.id, e.mode, e.stat, flags));
                            updates.updated_skipworktree = true;
                        }
                        continue;
                    }
                    // As with ordinary checkout, only --hard may discard
                    // local changes. Never recurse into excluded directories.
                    if gitlink
                        || e.mode == 0o160000
                        || e.stage != 0
                        || !matches!(file.mode & 0o170000, 0o100000 | 0o120000)
                        || ctx.repo.config.boolean("sparse.expectfilesoutsideofpatterns", false)?
                        || !force
                            && operation != Operation::Switch
                            && !(reapply && (index == next || sparse_unpack_update) && !e.flags.skip_worktree)
                    {
                        return Err(Error::unsupported("sparse checkout with materialized or stale skip bits"));
                    }
                    if sparse_unpack_update
                        && index != next
                        && e.stat.compare(e.mode, &file.stat, file.mode, policy, e.id == empty, false)
                            != Comparison::Clean
                    {
                        eprintln!("error: Entry '{}' not uptodate. Cannot merge.", String::from_utf8_lossy(path));
                        return Ok(false);
                    }
                    if (!force || e.flags.skip_worktree && !hard_reset)
                        && (crate::effects::index::mode(&file, Some(e.mode), policy)? != e.mode
                            || content_id(path, &file, true)? != Some(e.id))
                    {
                        if read_patterns && (!sparse_unpack_update || index == next) {
                            warn_removed.push(path.to_vec());
                            continue;
                        }
                        if operation != Operation::Switch
                            || e.flags.skip_worktree
                            || !matches!(change, Ok(Change::Keep))
                        {
                            return Err(Error::unsupported("dirty excluded checkout path"));
                        }
                        dirty_outside.push(path.to_vec());
                        continue;
                    }
                    if force && next.is_none() && !e.flags.skip_worktree {
                        warn_removed.push(path.to_vec());
                    }
                    observed_files.push((state.path, file));
                    displaced.push(path.to_vec());
                    expanded_on_disk |= collapsed && e.flags.skip_worktree;
                }
                match change {
                    Ok(Change::Keep) => {
                        if let Some(e) = entry.filter(|e| e.stage == 0 && !gitlink && !e.flags.skip_worktree) {
                            let flags = fori_index::Flags { skip_worktree: true, ..e.flags };
                            updates.push(path, Action::Stage(0, e.id, e.mode, e.stat, flags));
                            updates.updated_skipworktree = true;
                        }
                    }
                    Ok(Change::Replace(None)) => updates.push(path, Action::Remove),
                    Ok(Change::Replace(Some(item))) => {
                        let flags = fori_index::Flags { skip_worktree: true, ..Default::default() };
                        updates.push(path, Action::Stage(0, item.id, item.mode, Default::default(), flags));
                    }
                    _ => return Err(Error::unsupported("sparse checkout staged conflict")),
                }
                continue;
            }
        }
        if let Some(batch) = &mut nested
            && (discard || operation == Operation::Merge || index == prior || index == next)
        {
            if operation != Operation::Switch {
                batch.record(ctx, path, index, next)?;
            } else if !batch.try_record(ctx, path, index, next)? {
                let label = String::from_utf8_lossy(path);
                eprintln!(
                    "error: Submodule '{label}' could not be updated.\nerror: Cannot update submodule:\n\t{label}\n\nAborting"
                );
                return Ok(false);
            }
        }
        if !discard && matches!(state.decide(Mode::IndexOnly), Ok(Change::Keep)) {
            // A staged deletion can leave an untracked file behind, even
            // beneath a gitlink that the destination is about to introduce.
            if matches!(operation, Operation::Switch | Operation::ReadTree)
                && prior.is_some_and(|item| item.mode != 0o160000)
                && index.is_none()
                && next.is_none()
            {
                let parent = work.blocker(state.path)?;
                let candidate = if operation == Operation::ReadTree && !below_removal(path, &paths) {
                    Some(parent.unwrap_or(state.path))
                } else if parent.is_none() && operation == Operation::Switch {
                    Some(state.path)
                } else {
                    None
                };
                if let Some(candidate) = candidate
                    && let Some(file) = work.stat(candidate)?
                {
                    let directory = file.mode & 0o170000 == 0o040000;
                    let indexed_alias = operation == Operation::ReadTree
                        && ignore_case
                        && base.index.cursor().get(candidate.as_bytes(), 0)?.is_some_and(|e| {
                            e.stat.compare(e.mode, &file.stat, file.mode, policy, e.id == empty, false)
                                == Comparison::Clean
                        });
                    let obstructed = if indexed_alias {
                        false
                    } else if directory {
                        let mut cursor = base.index.cursor();
                        let mut failure = None;
                        let mut stale = None;
                        let vacant = work.vacant_after(candidate, |leaf| {
                            let mut allowed = || -> Result<bool> {
                                let Some(entry) = cursor.get(leaf, 0)? else {
                                    return Ok(
                                        !preserve_ignored && is_ignored(RepoPath::checked(leaf, hfs, ntfs)?, false)?
                                    );
                                };
                                // Git also wants the entries below an old file that
                                // is now a directory to be up to date.
                                if operation == Operation::ReadTree
                                    && entry.mode != 0o160000
                                    && work.stat(RepoPath::checked(leaf, hfs, ntfs)?)?.is_some_and(|file| {
                                        entry.stat.compare(
                                            entry.mode,
                                            &file.stat,
                                            file.mode,
                                            policy,
                                            entry.id == empty,
                                            false,
                                        ) != Comparison::Clean
                                    })
                                {
                                    stale = Some(leaf.to_vec());
                                }
                                Ok(true)
                            };
                            allowed().unwrap_or_else(|err| {
                                failure = Some(err);
                                false
                            })
                        })?;
                        if let Some(err) = failure {
                            return Err(err);
                        }
                        if let Some(name) = stale {
                            eprintln!("error: Entry '{}' not uptodate. Cannot merge.", String::from_utf8_lossy(&name));
                            return Ok(false);
                        }
                        !vacant
                    } else {
                        preserve_ignored || !is_ignored(candidate, false)?
                    };
                    if obstructed {
                        if operation == Operation::ReadTree {
                            report_untracked_removal(candidate);
                            return Ok(false);
                        }
                        if directory {
                            directories.insert(path);
                        }
                        untracked_removals.push(path);
                    }
                }
            }
            // A staged addition survives a two-tree checkout. If an incoming
            // file would replace its parent, the directory cannot be vacated.
            // Refuse before deleting any of the other tracked children.
            if index.is_some()
                && next.is_none()
                && path.iter().enumerate().any(|(pos, byte)| {
                    *byte == b'/'
                        && path.get(..pos).is_some_and(|dir| {
                            paths
                                .binary_search_by(|item: &PathState<'_, H>| item.path.as_bytes().cmp(dir))
                                .ok()
                                .and_then(|i| paths.get(i))
                                .is_some_and(|item| item.target.is_some())
                        })
                })
            {
                if let Some(retry) = retry {
                    *retry = Retry::Merge;
                } else {
                    report(
                        ctx,
                        &[(state.path, Refusal::Modified)],
                        operation == Operation::Integrate,
                        &directories,
                        &parents,
                        &[],
                    )?;
                }
                return Ok(false);
            }
            // Only paths left in place can differ after checkout. Compare
            // these before locking so conversion failures are still harmless.
            if let Some(out) = changes.as_deref_mut() {
                let actual = if let Some(e) = entry {
                    match observed.map_or_else(|| probe(state.path), Ok)? {
                        None => None,
                        Some(f) if e.mode == 0o160000 && f.mode & 0o170000 == 0o040000 => index,
                        Some(f) if f.mode & 0o170000 == 0o040000 => None,
                        Some(f) => {
                            let mode = crate::effects::index::mode(&f, Some(e.mode), policy)?;
                            let clean = e.stat.compare(e.mode, &f.stat, f.mode, policy, e.id == empty, false)
                                == Comparison::Clean
                                && !e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds);
                            let id = if clean { Some(e.id) } else { content_id(path, &f, false)? };
                            id.map(|id| Item { mode, id })
                        }
                    }
                } else {
                    None
                };
                report_change(out, path, next, actual);
            }
            if operation == Operation::Keep && index != next {
                // reset --keep follows the two-tree checkout with an index-only reset.
                updates.push(
                    path,
                    match next {
                        Some(item) => Action::Stage(0, item.id, item.mode, Default::default(), Default::default()),
                        None => Action::Remove,
                    },
                );
            } else {
                prime &= index == next;
            }
            continue;
        }
        let actual = if below_removal(path, &paths) {
            None
        } else if let Some(Some(file)) = observed {
            Some(file)
        } else {
            match probe(state.path) {
                Ok(None) if next.is_some_and(|item| item.mode != 0o160000) => {
                    missing.push(state.path);
                    None
                }
                Ok(actual) => actual,
                Err(error) => {
                    let Some(parent) = work.blocker(state.path)? else { return Err(error) };
                    if next.is_some() {
                        if force || !preserve_ignored && is_ignored(parent, false)? {
                            let Some(file) = work.stat(parent)? else { return Err(error) };
                            obstructions.push((parent.as_bytes().to_vec(), file));
                        } else {
                            // The blocking file may be tracked under a spelling
                            // that sorts after its prospective children.
                            blocked.push((paths.len(), parent, false));
                        }
                    }
                    None
                }
            }
        };
        if let Some(file) = actual {
            if standalone || matches!(file.mode & 0o170000, 0o100000 | 0o120000) {
                observed_files.push((state.path, file));
            }
            // Reject a directory-to-file replacement before scheduling any
            // child removals. A deletion alone may leave the empty cwd.
            if file.mode & 0o170000 == 0o040000
                && next.is_some_and(|item| item.mode != 0o160000)
                && work.is_cwd(state.path)?
            {
                let label = String::from_utf8_lossy(path);
                if discard || unrefreshed {
                    eprintln!("error: Refusing to remove '{label}' since it is the current working directory.");
                } else {
                    eprintln!("error: Refusing to remove the current working directory:\n\t{label}\n\nAborting");
                }
                return Ok(false);
            }
            state.disk = if file.mode & 0o170000 == 0o040000 && next.is_some_and(|item| item.mode == 0o160000) {
                // The gitlink changes, not the nested worktree. Report local
                // edits against the incoming link before taking the index lock.
                if recursion.is_none()
                    && let (Some(out), Some(link)) = (changes.as_deref_mut(), next)
                    && modified_gitlink(ctx, path, link.id)?
                {
                    out.extend_from_slice(b"M\t");
                    fori_diff::quote_path(out, path, high);
                    out.push(b'\n');
                }
                // A guarded forced checkout leaves an unchanged populated gitlink
                // in place. Recreating its directory would clear the cached stat.
                if operation == Operation::Discard
                    && recursion.is_none()
                    && verify.is_some()
                    && branch.is_some()
                    && sparse_rules.is_none()
                    && index == next
                    && entry.is_some_and(|e| e.stage == 0 && e.flags == fori_index::Flags::default())
                {
                    continue;
                }
                Disk::Missing
            } else if file.mode & 0o170000 == 0o040000 && entry.is_some_and(|e| e.mode == 0o160000) {
                if let Some(batch) = nested.as_ref().filter(|batch| batch.removes(path)) {
                    if next.is_some() || target.first_descendant(path)?.is_some() {
                        batch.vacate(&work, state.path, preserve_ignored, &mut displaced)?;
                        Disk::Clean
                    } else {
                        Disk::Missing
                    }
                } else if work.vacant_after(state.path, |_| false)? {
                    Disk::Clean
                } else if let Some(child) = target.first_descendant(path)? {
                    // A populated gitlink stays on disk. Do not let below_removal
                    // hide its files, or publish earlier edits before a collision.
                    let child = RepoPath::checked(child, hfs, ntfs)?;
                    if !discard
                        && work.stat(child)?.is_some()
                        && (preserve_ignored || !work.ignored(&fori_repo::Ignore::open(&ctx.repo)?, child, false)?)
                    {
                        report(
                            ctx,
                            &[(child, Refusal::Untracked)],
                            operation == Operation::Integrate,
                            &directories,
                            &parents,
                            &[],
                        )?;
                        return Ok(false);
                    }
                    return Err(Error::unsupported("checkout into populated submodule"));
                } else if next.is_none() {
                    covered.push(state.path);
                    eprintln!("warning: unable to rmdir '{}': Directory not empty", String::from_utf8_lossy(path));
                    Disk::Missing
                } else {
                    return Err(Error::unsupported("checkout over populated submodule"));
                }
            } else if force && next.is_some() && file.mode & 0o170000 == 0o040000 {
                if !standalone {
                    observed_files.push((state.path, file));
                }
                work.displace(state.path, &mut obstructions)?;
                Disk::VacatedDirectory
            } else if entry.is_none() && next.is_some() && file.mode & 0o170000 == 0o040000 {
                let mut cursor = base.index.cursor();
                let mut ignored = Vec::new();
                let mut child_dirs = Vec::new();
                let vacant = work.inspect_entries(state.path, |leaf, stat| {
                    if stat.mode & 0o170000 == 0o040000 {
                        if standalone {
                            child_dirs.push((leaf.to_vec(), stat));
                        }
                        return true;
                    }
                    match cursor.get(leaf, 0) {
                        Ok(Some(_)) => return true,
                        Err(_) => return false,
                        Ok(None) => (),
                    }
                    if preserve_ignored {
                        return false;
                    }
                    ignored.push((leaf.to_vec(), stat));
                    true
                })?;
                let mut safe = vacant;
                if vacant && !ignored.is_empty() {
                    for (leaf, _) in &ignored {
                        if !is_ignored(RepoPath::checked(leaf, hfs, ntfs)?, false)? {
                            safe = false;
                            break;
                        }
                    }
                }
                if safe {
                    if standalone {
                        obstructions.extend(child_dirs);
                        obstructions.extend(ignored);
                    } else {
                        displaced.extend(ignored.into_iter().map(|(path, _)| path));
                    }
                    Disk::VacatedDirectory
                } else {
                    directories.insert(path);
                    Disk::Untracked
                }
            } else if unrefreshed
                && file.mode & 0o170000 == 0o040000
                && entry.is_some()
                && !work.vacant_after(state.path, |_| false)?
            {
                // A conflicted file can have been replaced by an unrelated directory.
                directories.insert(path);
                Disk::Untracked
            } else if entry.is_some_and(|e| e.stage != 0) {
                // reset --merge discards conflict markers without treating
                // them as unstaged changes to a resolved file.
                Disk::Clean
            } else if let Some(e) = entry {
                let comparison = e.stat.compare(e.mode, &file.stat, file.mode, policy, e.id == empty, false);
                // A racy writer can clear only the cached size of an otherwise
                // matching filtered file. Verify its cleaned bytes exactly once;
                // a zero size alone never licenses overwriting local changes.
                let comparison = if comparison == Comparison::DataChanged
                    && operation == Operation::Switch
                    && e.mode & 0o170000 == 0o100000
                    && e.stat.size == 0
                    && e.id != empty
                    && (fori_index::StatData { size: file.stat.size, ..e.stat }).matches(&file.stat, policy)
                {
                    Comparison::CheckContent
                } else {
                    comparison
                };
                match comparison {
                    Comparison::Clean if !e.stat.is_racy(e.mode, base.timestamp(), policy.nanoseconds) => Disk::Clean,
                    Comparison::Clean | Comparison::CheckContent
                        if comparison == Comparison::Clean
                            || restore_saved
                            || (!discard && !unrefreshed)
                            || (force
                                && index == next
                                && e.mode & 0o170000 == 0o100000
                                && file.stat.size == e.stat.size) =>
                    {
                        // A stat-only change must not expose unchanged bytes to a failed reset write.
                        let actual = content_id(path, &file, discard && comparison == Comparison::CheckContent)?;
                        updates.compared(position.ok_or_else(|| Error::corrupt("missing checkout slot"))?);
                        if actual == Some(e.id) {
                            // A hard reset can keep the bytes but must refresh a copied file's stat.
                            if force && index == next && comparison == Comparison::CheckContent {
                                updates.push(path, Action::Refresh(file.stat));
                            }
                            Disk::Clean
                        } else {
                            Disk::Modified
                        }
                    }
                    _ => Disk::Modified,
                }
            } else if force {
                Disk::Untracked
            } else if is_ignored(state.path, file.mode & 0o170000 == 0o040000)? {
                Disk::Ignored
            } else {
                Disk::Untracked
            };
        }
        // A case-only rename can sort in either direction. Defer the new
        // spelling until the old tracked path has passed its own stat and
        // content checks. A dirty/staged old path cannot authorize a write.
        if (state.disk == Disk::Untracked || (preserve_ignored && state.disk == Disk::Ignored))
            && (operation == Operation::DiscardTracked || (ignore_case && entry.is_none() && next.is_some()))
        {
            blocked.push((paths.len(), state.path, true));
        }
        paths.push(state);
    }
    let mut removing = std::collections::HashMap::new();
    drop(cleaner);
    drop(probe);
    if !blocked.is_empty() && ignore_case {
        for candidate in &paths {
            if candidate.index.is_some()
                && candidate.disk != Disk::Missing
                && let Ok(Change::Replace(next)) = candidate.decide(mode)
            {
                removing.insert(candidate.path.as_bytes().to_ascii_lowercase(), (candidate.path, next.is_none()));
            }
        }
    }
    let mut folded = Vec::new();
    let mut directory_aliases = std::collections::BTreeMap::new();
    for (slot, parent, leaf) in blocked {
        let mut original = None;
        let start = covered.len();
        // A directory may be opened through the target's spelling. Only
        // accept aliases of clean leaves actually scheduled for deletion.
        if leaf
            && ignore_case
            && directories.contains(parent.as_bytes())
            && work.vacant_after(parent, |name| {
                folded.clear();
                folded.extend(name.iter().map(u8::to_ascii_lowercase));
                let Some(&(old, true)) = removing.get(&folded) else { return false };
                if !RepoPath::new(name).and_then(|path| work.same_file(old, path)).unwrap_or(false) {
                    return false;
                }
                let Some(prefix) = old.as_bytes().get(..parent.as_bytes().len()) else { return false };
                covered.push(old);
                *original.get_or_insert(prefix) == prefix
            })?
        {
            if let Some(prefix) = original.filter(|p| *p != parent.as_bytes()) {
                directory_aliases.insert(parent.as_bytes(), RepoPath::new(prefix)?);
            }
            directories.remove(parent.as_bytes());
            paths.get_mut(slot).ok_or_else(|| Error::invalid("checkout directory alias"))?.disk =
                Disk::VacatedDirectory;
            continue;
        }
        covered.truncate(start);
        // A parent replaced by another file is also vacated before
        // checkout. Its new contents participate in ordered D/F collisions.
        if !directories.contains(parent.as_bytes())
            && let Some(&(alias, deleted)) = removing.get(&parent.as_bytes().to_ascii_lowercase())
            && (!leaf || deleted)
            && work.same_file(alias, parent)?
        {
            if deleted {
                covered.push(alias);
            }
            if leaf {
                // Only remove the old name. A second unlink could delete a
                // replacement created between the two removals.
                paths.get_mut(slot).ok_or_else(|| Error::invalid("checkout alias"))?.disk = Disk::Missing;
            } else if alias != parent {
                directory_aliases.insert(parent.as_bytes(), alias);
            }
            continue;
        }
        if force && leaf {
            continue;
        }
        if discard || operation == Operation::ReadTree {
            report_untracked(parent.as_bytes(), directories.contains(parent.as_bytes()));
            return Ok(false);
        }
        let state = paths.get_mut(slot).ok_or_else(|| Error::invalid("checkout obstruction"))?;
        if !leaf {
            parents.insert(state.path.as_bytes(), parent.as_bytes());
        }
        state.disk = Disk::Untracked;
    }
    if !untracked_removals.is_empty() {
        // A staged deletion also needs the -m recovery ref before the protected reset.
        if !preserve_ignored && let Some(retry) = retry {
            *retry = if untracked_removals.iter().any(|path| directories.contains(path)) {
                Retry::SaveOnly
            } else {
                Retry::Merge
            };
            return Ok(false);
        }
        let reasons: Vec<_> =
            paths.into_iter().filter_map(|state| state.decide(mode).err().map(|reason| (state.path, reason))).collect();
        report(ctx, &reasons, false, &directories, &parents, &untracked_removals)?;
        return Ok(false);
    }
    let mut plan = match plan(paths, mode)? {
        Decision::Ready(plan) => plan,
        Decision::Refused(reasons) => {
            if matches!(operation, Operation::ReadTree | Operation::Keep)
                && let Some((path, Refusal::Staged)) = reasons.first()
            {
                eprintln!(
                    "error: Entry '{}' would be overwritten by merge. Cannot merge.",
                    String::from_utf8_lossy(path.as_bytes())
                );
            } else if unrefreshed && let Some((path, Refusal::Untracked)) = reasons.first() {
                let name = parents.get(path.as_bytes()).copied().unwrap_or(path.as_bytes());
                report_untracked(name, directories.contains(name));
            } else if unrefreshed && let Some((path, Refusal::Modified)) = reasons.first() {
                let prefix = match recursion {
                    Some(nested::Phase::Check(_, _, name, _)) if !name.is_empty() => {
                        format!("{}/", String::from_utf8_lossy(name))
                    }
                    _ => String::new(),
                };
                eprintln!(
                    "error: Entry '{prefix}{}' not uptodate. Cannot merge.",
                    String::from_utf8_lossy(path.as_bytes())
                );
            } else if let Some(retry) = retry
                && (!reasons.iter().any(|(_, reason)| *reason == Refusal::Untracked)
                    || changes.as_ref().is_some_and(|out| !out.is_empty()))
            {
                *retry = Retry::Merge;
            } else {
                report(ctx, &reasons, operation == Operation::Integrate, &directories, &parents, &[])?;
            }
            return Ok(false);
        }
    };
    updates.check_paths(ctx)?;
    crate::effects::index::check_checkout(ctx, &plan)?;
    for (name, stat) in &obstructions {
        observed_files.push((RepoPath::new(name)?, *stat));
    }
    plan.displace(displaced.iter().chain(obstructions.iter().map(|(p, _)| p)))?;
    plan.expect_removals(observed_files)?;
    if dry_run {
        return Ok(true);
    }
    // Pruning and recovery must use the same spelling as the outgoing children.
    // Keep the observed directory identity and the target's spelling for installation.
    if !directory_aliases.is_empty() {
        for name in &mut plan.removals {
            if let Some(old) = directory_aliases.get(name.as_bytes()) {
                *name = *old;
            }
        }
    }
    // Unlike reset/read-tree, unpack-trees repairs TREE from the resulting entries.
    let repair = !incremental
        && !physical
        && overlay.is_none()
        && !trees.can_skip_subtrees()
        && matches!(operation, Operation::Switch | Operation::Integrate);
    let payload = if prime && (incremental || repair) {
        Some(checkout_cache(&Store(objects), &base.index, &plan, incremental.then_some(to))?)
    } else if !prime && sparse_checkout && !collapsed && operation == Operation::Switch {
        // Repair retained staging against stored trees; checkout must not write new objects.
        Some(checkout_cache(&Store(objects), &updates.project(ctx, base)?, &plan, None)?)
    } else {
        None
    };
    // Full walks supply the target cache. Physical splices instead
    // invalidate conflict ancestors in the existing sparse cache.
    let conflict_cache = match &overlay {
        Some(overlay) if prime && !physical => overlay.cache(&target.cache, right)?,
        _ => None,
    };
    // Clone and worktree add normally start without any attribute files. Confirm
    // that this still holds after the reference hooks: a hook can populate
    // the worktree. Use the empty index as the directory-rule source rather
    // than opening each not-yet-created parent once per file. Global and
    // info/attributes rules, filters and the source treeish still apply.
    let fresh = matches!(operation, Operation::Clone | Operation::Discard)
        && base.index.is_empty()
        && plan.removals.is_empty()
        && !plan.files.is_empty()
        && std::fs::read_dir(ctx.root()?)
            .is_ok_and(|mut dir| dir.all(|entry| entry.is_ok_and(|e| e.file_name() == ".git")));
    let same_paths = plan.removals.len() == plan.files.len()
        && plan.removals.iter().zip(&plan.files).all(|(old, (new, _))| old == new);
    let mut same_raw_rules = false;
    let mut prepared = if local_child {
        let fallback = checkout_index::use_worktree_attributes(base, &plan)?;
        checkout_index::prepare_resolved(ctx, objects, base, destination, &plan, fallback)?
    } else if fresh
        && !plan.files.iter().any(|(path, _)| {
            path.as_bytes()
                .rsplit(|&b| b == b'/')
                .next()
                .is_some_and(|leaf| leaf.eq_ignore_ascii_case(b".gitattributes"))
        })
    {
        let mut incoming = checkout_index::prepare_paths(ctx, objects, base, None, &plan, false)?;
        incoming.source = destination;
        incoming
    } else {
        let source = overlay.as_ref().map_or(destination, |o| o.attributes(destination));
        if (branch_checkout || reset_backups)
            && !collapsed
            && overlay.is_none()
            && obstructions.is_empty()
            && displaced.is_empty()
            && directory_aliases.is_empty()
            && plan.removals.len() == plan.files.len()
            && (!reset_backups || same_paths)
            && plan.edits.len() == plan.files.len()
            && plan.files.iter().all(|(_, item)| matches!(item.mode, 0o100644 | 0o100755))
            && checkout_index::use_worktree_attributes(base, &plan)?
        {
            same_raw_rules = true;
            checkout_index::prepare_planned(
                ctx,
                objects,
                base,
                source,
                &plan,
                checkout_index::Rules::TrackRaw(&mut same_raw_rules),
            )?
        } else {
            checkout_index::prepare(ctx, objects, base, source, &plan)?
        }
    };
    if let Some((commit, reference)) = branch {
        prepared.source = Some(commit);
        prepared.reference = reference.map(<[u8]>::to_vec);
    } else if operation == Operation::Clone && prepared.has_filters() {
        // Clone publishes HEAD before checkout. Smudge requests identify
        // that commit, not the tree used to resolve attributes above.
        let head = revision::head::<H>(&ctx.repo.layout)?;
        let id = head.id.ok_or_else(|| Error::invalid("missing clone HEAD"))?;
        if revision::tree(objects, id, &mut Vec::new())? != to {
            return Err(Error::invalid("clone HEAD changed before checkout"));
        }
        prepared.source = Some(id);
        prepared.reference = (head.name != b"HEAD").then_some(head.name);
    }
    if read_patterns && !plan.removals.is_empty() {
        prepared.check_blobs(objects, &plan)?;
    }
    if recursion.is_some() {
        if prepared.has_filters() {
            match recursion {
                Some(nested::Phase::Root | nested::Phase::Apply(1, None, true)) => {
                    prepared.prefilter(ctx, base, &plan, |id, data| crate::merge::read_blob(objects, id, data))?;
                }
                Some(nested::Phase::Check(1, None, _, Some(filtered))) => {
                    prepared.check_prefilter(ctx, &plan)?;
                    filtered.set(true);
                }
                _ => return Err(Error::unsupported("filtered child or pull checkout")),
            }
        }
        prepared.check_blobs(objects, &plan)?;
        if matches!(recursion, Some(nested::Phase::CheckLocal | nested::Phase::Check(..))) {
            checkout_index::preflight_index(ctx, objects, base, &plan)?;
            return Ok(true);
        }
    }
    let mut work = if fresh && !prepared.has_filters() {
        let layout = &ctx.repo.layout;
        let mac_bulk = cfg!(target_os = "macos") && plan.files.len() >= 8_192;
        let workers = if layout.git_dir == layout.common_dir {
            if mac_bulk { 8 } else { 4 }
        } else if ctx.repo.config.get("checkout.workers").is_none()
            && layout.git_dir.parent() == Some(layout.common_dir.join("worktrees").as_path())
            && !crate::effects::registration::sibling_checkout_busy(&layout.git_dir)
        {
            if mac_bulk { 8 } else { 2 }
        } else {
            1
        };
        work.initial_population(&ctx.repo.config, workers)
    } else {
        work
    };
    let verify_recursive_patterns = || -> Result<()> {
        if recursion.is_some() {
            crate::sparse_checkout::verify_patterns(ctx, patterns.as_deref(), "recursive checkout")?;
        }
        Ok(())
    };
    let before_checkout = |work: &Worktree| -> Result<()> {
        verify_recursive_patterns()?;
        if restore_saved {
            crate::sparse_checkout::verify_patterns(ctx, patterns.as_deref(), "am restore")?;
        } else if unpack {
            crate::read_tree::verify_rules(ctx, patterns.as_deref())?;
        }
        if let Some(verify) = verify {
            verify()?;
        }
        crate::stash::cleanup::ready(
            stash_check.map_or(Ok(()), |check| check(ctx)),
            Ok(()),
            stash_inputs.map_or(Ok(()), |check| check(ctx)),
        )?;
        // A clean filter or peer may have withdrawn permission to overwrite an ignored path.
        if !exclusions.is_empty() {
            let fresh = crate::sparse_checkout::current_repo(ctx)?;
            let global = fori_repo::Ignore::open(&fresh)?;
            for (name, &directory) in &exclusions {
                if !work.ignored(&global, RepoPath::new(name)?, directory)? {
                    return Err(Error::invalid("ignore rules changed during checkout"));
                }
            }
        }
        for (paths, reason) in [
            (&dirty_outside, "are not up to date and were left"),
            (&already_present, "were already present and thus not updated"),
        ] {
            if !paths.is_empty() {
                eprintln!("warning: The following paths {reason} despite sparse patterns:");
                for path in paths {
                    eprintln!("\t{}", String::from_utf8_lossy(path));
                }
                eprintln!();
            }
        }
        if !already_present.is_empty() || !dirty_outside.is_empty() {
            eprintln!("After fixing the above paths, you may want to run `git sparse-checkout reapply`.");
        }
        for path in &warn_removed {
            eprintln!(
                "error: Path '{}' not uptodate; will not remove from working tree.",
                String::from_utf8_lossy(path)
            );
        }
        Ok(())
    };
    if !collapsed {
        checkout_index::preflight_index(ctx, objects, base, &plan)?;
    }
    let preimages = overlay.as_ref().map(|_| checkout_index::merge_preimages(&work, base, &plan)).transpose()?;
    // The stash is already published; a failed reset must not turn a still
    // modified worktree path into a deletion on the next push.
    let local = standalone
        && !plan.removals.is_empty()
        && (branch_checkout
            || recover_inputs
            || unpack
            || discard
            || !exclusions.is_empty()
            || !directory_aliases.is_empty());
    let backed =
        if (branch_checkout || reset_backups) && local && !collapsed && !crate::submodule::children::partial(&ctx.repo)
        {
            checkout_index::rollback_blobs(ctx, objects, base, &plan, same_raw_rules)?
        } else {
            checkout_index::BackedInputs::default()
        };
    let restore_blobs = |work: &Worktree, unchanged| backed.restore(work, objects, unchanged);
    // A populated gitlink can remain, and a folded rename covers the old name with the new output.
    let guarded = local || standalone && discard && plan.removals.is_empty();
    // Without a callback or inode backup there is no extra publication check
    // on the ordinary branch path. Rollback still proves each output before removal.
    let plain_branch = operation == Operation::Switch
        && !recover_inputs
        && !prepared.has_filters()
        && backed.covers(plan.removals.len())
        && exclusions.is_empty()
        && directory_aliases.is_empty();
    let check_outputs = (guarded && !plain_branch).then(|| {
        covered.sort_unstable();
        prepared.remember_outputs();
        let outputs = crate::restore::output_check(&plan, &covered, false);
        move |work: &Worktree, stats: &[_]| {
            outputs(work, stats)?;
            stash_check.map_or(Ok(()), |check| check(ctx))
        }
    });
    let cleanup = prepared.checkout_cleanup(
        base,
        &plan,
        retain_restored,
        preimages.as_deref(),
        guarded || unpack,
        &restore_blobs,
    );
    let check_index = unpack.then(|| checkout_index::index_guard(base));
    let after_unpack = || -> Result<()> {
        verify_recursive_patterns()?;
        if let Some(check) = &check_index {
            crate::read_tree::verify_rules(ctx, patterns.as_deref())?;
            if let Some(verify) = verify {
                verify()?;
            }
            check(ctx)?;
        }
        Ok(())
    };
    let save_inputs = |work: &mut Worktree| {
        let plain_reset = reset_backups && backed.covers(plan.removals.len()) && exclusions.is_empty();
        if same_raw_rules && !ignore_case && same_paths && (plain_branch || plain_reset) {
            work.track_clean_replacements(plan.removals.len());
            return Ok(());
        }
        for (&name, &old) in &directory_aliases {
            work.record_directory_alias(name, old);
        }
        crate::restore::save_displaced_or_backed(
            ctx,
            work,
            &plan,
            displaced
                .iter()
                .map(Vec::as_slice)
                .chain(obstructions.iter().map(|(name, _)| name.as_slice()))
                .chain(directory_aliases.values().map(|path| path.as_bytes())),
            &backed.mask,
        )
    };
    if collapsed {
        let rules = sparse_rules.ok_or_else(|| Error::invalid("missing sparse checkout rules"))?;
        if !prime && operation != Operation::Switch {
            return Err(Error::unsupported("sparse index with pending staged changes"));
        }
        for (path, change) in &plan.edits {
            let action = match change {
                Change::Replace(None) => Action::Remove,
                Change::Replace(Some(item)) => {
                    Action::Stage(0, item.id, item.mode, Default::default(), Default::default())
                }
                _ => return Err(Error::invalid("unexpected sparse checkout conflict")),
            };
            updates.push(path.as_bytes(), action);
        }
        updates.updated_workdir = true;
        updates.updated_skipworktree = true;
        updates.discard_undo = !preserve_undo && base.index.extension(b"REUC").is_some();
        let mut names = Vec::new();
        let (retained, absent) = sparse::retain(&plan, &missing, &mut names)?;
        let advise = expanded_on_disk && crate::sparse_checkout::advise_expansion(ctx)?;
        let mut written = Vec::new();
        if local {
            save_inputs(&mut work)?;
        }
        let result = updates
            .sparse_reset(
                ctx,
                snapshot,
                // Reset keeps the siblings of an explicit staged edit expanded
                // until a subsequent sparse-checkout reapply.
                |dir| {
                    let pos = keep_expanded.partition_point(|path| path.as_slice() < dir);
                    !rules.includes(dir) && !keep_expanded.get(pos).is_some_and(|p| p.starts_with(dir))
                },
                || {
                    before_checkout(&work)?;
                    if !retained.removals.is_empty() {
                        work.verify_absent(&absent)?;
                    }
                    if advise {
                        crate::sparse_checkout::expansion_advice(ctx);
                    }
                    written = nested::materialize(ctx, &mut nested, &retained, || {
                        verify_recursive_patterns()?;
                        checkout_index::materialize(ctx, objects, prepared, &work, &retained)
                    })?;
                    after_unpack()?;
                    if let Some(check) = check_outputs {
                        check(&work, &written)?;
                    }
                    Ok(retained
                        .files
                        .iter()
                        .zip(&written)
                        .map(|((path, _), &stat)| (path.as_bytes().to_vec(), stat))
                        .collect())
                },
            )
            .inspect_err(|_| cleanup(ctx, &work, &written, None));
        crate::restore::finish_inputs(&mut work, true, result)?;
        return Ok(true);
    }
    if let Some(forward) = forward {
        (forward.original)()?;
    }
    let lock = LockedIndex::reserve(ctx, base)?;
    before_checkout(&work)?;
    if !plan.removals.is_empty() {
        work.verify_absent(&missing)?;
    }
    if local {
        save_inputs(&mut work)?;
    } else if let Some(proven) = preimages.as_deref().filter(|v| v.iter().any(Option::is_some)) {
        let dir = crate::effects::claim::Claimed::create(&ctx.repo.layout.git_dir)?;
        let pin = dir.directory_handle()?.try_clone().map_err(|e| Error::io("pin merge inputs", dir.path(), e))?;
        work.save_merge_inputs(pin, dir.path(), &plan, proven);
        // Never recursively clean up a disputed input, even during unwind.
        dir.retain();
    }
    let result = (|| {
        let stats = nested::materialize(ctx, &mut nested, &plan, || {
            verify_recursive_patterns()?;
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            let _ = clone_from;
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            let stats = if let Some(source) = clone_from.filter(|_| fresh && !sparse_checkout && prepared.is_raw()) {
                crate::worktree::cow::materialize(ctx, objects, prepared, &work, &plan, source)?
            } else {
                checkout_index::materialize(ctx, objects, prepared, &work, &plan)?
            };
            #[cfg(not(any(target_os = "macos", target_os = "linux")))]
            let stats = checkout_index::materialize(ctx, objects, prepared, &work, &plan)?;
            for path in retained_gitlinks {
                eprintln!("warning: unable to rmdir '{}': Directory not empty", String::from_utf8_lossy(path));
            }
            Ok(stats)
        })?;
        // Switching to an existing branch writes even an unchanged index. A
        // branch created from HEAD can instead keep the old image untouched.
        updates.force_write = force_write;
        updates.updated_workdir = true;
        updates.discard_undo = unmerged || (!preserve_undo && base.index.extension(b"REUC").is_some());
        let mut written = stats.iter().copied();
        for (path, change) in plan.edits {
            let action = match change {
                Change::Replace(None) => Action::Remove,
                Change::Replace(Some(item)) => Action::Stage(
                    0,
                    item.id,
                    item.mode,
                    written.next().ok_or_else(|| Error::invalid("missing written stat"))?,
                    fori_index::Flags {
                        skip_worktree: manual_skip.binary_search(&path.as_bytes()).is_ok(),
                        ..Default::default()
                    },
                ),
                _ => return Err(Error::invalid("unexpected switch conflict")),
            };
            if !overlay.as_ref().is_some_and(|o| o.replaces(path.as_bytes())) {
                updates.push(path.as_bytes(), action);
            }
        }
        Ok(stats)
    })();
    if result.is_err() {
        work.restore_unopened();
        restore_blobs(&work, base.unchanged(&ctx.repo.layout.index_file));
    }
    let mut failed_strategy = false;
    let result = result.and_then(|stats| {
        let strategy = overlay.as_ref().is_some_and(|o| o.strategy);
        let staged = overlay.map(|o| o.stage(ctx, &mut updates)).transpose();
        if strategy
            && let Err(error) = &staged
            && error.is_required_compaction_failure()
            && matches!(error.reason(), fori_core::Reason::Io { .. })
        {
            // Git rolls back the proposed index and runs read-tree --reset -u.
            // Keep the original lock and stage its replacement before restoring any paths.
            eprintln!("error: {error}");
            failed_strategy = true;
            let mut reset = Updates::for_image(&snapshot);
            reset.force_write = true;
            return lock.bind(snapshot)?.check(ctx, reset)?.publish_after(ctx, || {
                let original = crate::stage::Snapshot::read(&ctx.repo.layout.index_file)?;
                cleanup(ctx, &work, &stats, Some(&original));
                Ok(())
            });
        }
        (|| {
            let _phase = clone_from.is_some().then(|| fori_core::trace::region("worktree", "checkout_index"));
            if let Some(clean) = staged? {
                prime &= clean;
            }
            let mut checked = lock.bind(snapshot)?.check(ctx, updates)?;
            if physical && prime {
                checked.tree(ctx, objects)?;
            } else if let Some(cache) = payload.or(conflict_cache) {
                checked.prime(ctx, &cache)?;
            } else if prime {
                checked.prime(ctx, &target.cache)?;
            }
            after_unpack()?;
            checked.publish_after(ctx, || check_outputs.map_or(Ok(()), |check| check(&work, &stats)))
        })()
        .inspect_err(|_| cleanup(ctx, &work, &stats, None))
    });
    if local {
        crate::restore::finish_inputs(&mut work, true, result)?;
        return Ok(true);
    }
    let mut reader = None;
    let mut bytes = Vec::new();
    let released = work.release_merge_inputs(result.is_ok() && !failed_strategy, |slot| {
        let Some(id) = preimages.as_ref().and_then(|ids| ids.get(slot).copied().flatten()) else { return false };
        bytes.clear();
        reader.get_or_insert_with(|| objects.reader()).read(&id, &mut bytes).is_ok_and(|kind| kind == ObjectKind::Blob)
            && fori_core::hash_object::<H>(ObjectKind::Blob, &bytes).is_ok_and(|actual| actual == id)
    });
    if result.is_err()
        && let Err(e) = &released
    {
        eprintln!("error: {e}");
    }
    result?;
    released.inspect_err(|_| eprintln!("warning: merge index was installed; inspect the worktree before retrying"))?;
    Ok(!failed_strategy)
}

// Checkout already has the target tree. Compute just the TREE extension,
// reusing clean subtrees; never write objects (including the empty tree).
pub(super) fn checkout_cache<H: HashKind>(
    store: &Store<'_, H>,
    index: &fori_index::Image<H>,
    plan: &fori_work::checkout::Plan<'_, H>,
    target: Option<Id<H>>,
) -> Result<Vec<u8>> {
    let mut edits = Vec::with_capacity(plan.edits.len());
    for (name, change) in &plan.edits {
        let path = name.as_bytes();
        edits.push(match change {
            Change::Replace(None) => fori_index::Edit::Remove(path),
            Change::Replace(Some(item)) => fori_index::Edit::Put(fori_index::Entry {
                path,
                stage: 0,
                id: item.id,
                mode: item.mode,
                flags: Default::default(),
                stat: Default::default(),
            }),
            _ => return Err(Error::invalid("unexpected checkout cache edit")),
        });
    }
    repair_cache(store, &index.splice(&edits, &Default::default())?, target)
}

pub(super) fn repair_cache<H: HashKind>(
    store: &Store<'_, H>,
    splice: &fori_index::Splice<'_, H>,
    target: Option<Id<H>>,
) -> Result<Vec<u8>> {
    struct CacheOnly<'a, H: HashKind>(&'a Store<'a, H>);
    impl<H: HashKind> fori_diff::ReadTrees<H> for CacheOnly<'_, H> {
        fn read_tree(&self, id: Id<H>, buf: &mut Vec<u8>) -> Result<()> {
            self.0.read_tree(id, buf)
        }
    }
    impl<H: HashKind> fori_diff::PublishTrees<H> for CacheOnly<'_, H> {
        fn verify(&self, _: &[Id<H>]) -> Result<()> {
            Ok(())
        }
        fn store(&self, data: &[u8]) -> Result<Id<H>> {
            hash_object(ObjectKind::Tree, data)
        }
    }
    let (actual, payload) = fori_diff::trees_for_splice(&CacheOnly(store), splice)?;
    if let Some(target) = target {
        if actual != target {
            return Err(Error::corrupt("checkout tree does not match target"));
        }
        return Ok(payload);
    }
    let mut cache = fori_index::Index::checkout_cache(&payload, splice.len(), actual)?;
    store.repair(&mut cache)?;
    let mut out = Vec::new();
    cache.encode(&mut out)?;
    Ok(out)
}

pub(super) fn below_removal<H: HashKind>(name: &[u8], earlier: &[PathState<'_, H>]) -> bool {
    name.iter().enumerate().filter(|(_, byte)| **byte == b'/').any(|(i, _)| {
        let Some(parent) = name.get(..i) else { return false };
        earlier
            .binary_search_by(|s| s.path.as_bytes().cmp(parent))
            .ok()
            .and_then(|pos| earlier.get(pos))
            .is_some_and(|s| s.index.is_some() && s.target.is_none())
    })
}

pub(super) fn report_untracked_removal(path: RepoPath<'_>) {
    eprintln!(
        "error: Untracked working tree file '{}' would be removed by merge.",
        String::from_utf8_lossy(path.as_bytes())
    );
}

pub(super) fn report_untracked(name: &[u8], directory: bool) {
    let label = String::from_utf8_lossy(name);
    if directory {
        eprintln!("error: Updating '{label}' would lose untracked files in it");
    } else {
        eprintln!("error: Untracked working tree file '{label}' would be overwritten by merge.");
    }
}

fn report(
    ctx: &Context<'_>,
    reasons: &[(RepoPath<'_>, Refusal)],
    merge: bool,
    directories: &std::collections::BTreeSet<&[u8]>,
    parents: &std::collections::BTreeMap<&[u8], &[u8]>,
    removed: &[&[u8]],
) -> Result<()> {
    use std::io::Write;
    let (action, verb) = if merge { ("merge", "merge") } else { ("checkout", "switch branches") };
    let advice = crate::advice(&ctx.repo.config, "advice.commitbeforemerge")?;
    let mut err = std::io::stderr().lock();
    let write = |e| Error::io("write", "stderr", e);
    // Git keeps staged and unstaged refusals separate even though their titles match.
    for group in [Refusal::Staged, Refusal::Modified, Refusal::Untracked] {
        let untracked = group == Refusal::Untracked;
        if untracked {
            rejected_paths(
                &mut err,
                "Updating the following directories would lose untracked files in them",
                directories.iter().copied().filter(|name| {
                    !reasons
                        .binary_search_by_key(name, |(p, _)| p.as_bytes())
                        .ok()
                        .and_then(|i| reasons.get(i))
                        .is_some_and(|(_, reason)| *reason == Refusal::Staged)
                }),
                "",
            )
            .map_err(write)?;
        }
        let paths = reasons.iter().filter_map(|(path, reason)| {
            let name = path.as_bytes();
            if *reason != group || untracked && directories.contains(name) {
                return None;
            }
            // A rejected removal already accounts for its obstructed children.
            if untracked
                && !removed.is_empty()
                && name
                    .iter()
                    .enumerate()
                    .any(|(i, b)| *b == b'/' && name.get(..i).is_some_and(|p| removed.binary_search(&p).is_ok()))
            {
                return None;
            }
            Some(parents.get(name).copied().unwrap_or(name))
        });
        let (title, hint) = if untracked {
            ("The following untracked working tree files", "Please move or remove them")
        } else {
            ("Your local changes to the following files", "Please commit your changes or stash them")
        };
        let hint = if advice { format!("{hint} before you {verb}.") } else { String::new() };
        rejected_paths(&mut err, &format!("{title} would be overwritten by {action}"), paths, &hint).map_err(write)?;
        if untracked {
            rejected_paths(
                &mut err,
                &format!("{title} would be removed by {action}"),
                removed.iter().copied().filter(|name| !directories.contains(name)),
                &hint,
            )
            .map_err(write)?;
        }
    }
    writeln!(err, "Aborting").map_err(write)
}

fn rejected_paths<'a>(
    out: &mut impl std::io::Write,
    title: &str,
    paths: impl Iterator<Item = &'a [u8]>,
    hint: &str,
) -> std::io::Result<()> {
    let mut paths = paths.peekable();
    if paths.peek().is_some() {
        writeln!(out, "error: {title}:")?;
        for path in paths {
            out.write_all(b"\t")?;
            out.write_all(path)?;
            out.write_all(b"\n")?;
        }
        writeln!(out, "{hint}")?;
    }
    Ok(())
}
