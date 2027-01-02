//! Create an independent registration and populate its index through the same
//! one-tree checkout as reset --hard. Never backdate the new worktree files.
use super::{Context, Error, ExitStatus, HashKind, RefName, RefStore, Result, check_result_index, fs, refs};
use crate::effects::registration::{Pending, unchanged};
use crate::prune_packed::Stamp;
use crate::{branch, effects::hooks::Hook, reset, revision};
use fori_refs::{Change, Edit, Expected, Follow};
use fori_repo::{RefStorage, Repository};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(super) struct RelativeLinks {
    original: Vec<u8>,
    enabled: Option<fs::Metadata>,
    upgrade: bool,
}

// Repository format comes from the common config alone, never a command
// override. An unknown v0 extension could make a v1 repository unreadable.
pub(super) fn link_format(ctx: &Context<'_>, relative: bool) -> Result<Option<RelativeLinks>> {
    if !relative {
        return Ok(None);
    }
    let file = ctx.repo.layout.common_dir.join("config");
    if !file.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
        return Err(Error::unsupported("relative worktrees without regular config"));
    }
    let (original, metadata) = crate::bounded::Budget::new(16 << 20).regular_file(&file)?;
    let mut local = fori_repo::Config::default();
    local.parse(fori_repo::Source { scope: fori_repo::Scope::Local, file: None }, &original)?;
    let upgrade = local.integer("core.repositoryformatversion", 0)? == 0;
    if upgrade && local.entries().any(|(_, key, _)| key.starts_with(b"extensions.")) {
        return Err(Error::unsupported("repository format upgrade with extensions"));
    }
    let enabled = !upgrade && local.boolean("extensions.relativeworktrees", false)?;
    if !enabled {
        rustix::fs::access(&file, rustix::fs::Access::WRITE_OK)
            .map_err(|e| Error::io("write repository format", &file, e.into()))?;
    }
    Ok(Some(RelativeLinks { original, enabled: enabled.then_some(metadata), upgrade }))
}

impl RelativeLinks {
    // Compare the whole image under config.lock: a new extension can make a
    // previously safe v0 upgrade invalid even if neither edited key changed.
    pub(super) fn enable(self, ctx: &Context<'_>) -> Result<()> {
        use crate::config::{
            LocalPair::{Check, ReplaceAll},
            Outcome, Request,
        };
        let path = ctx.repo.layout.common_dir.join("config");
        if let Some(metadata) = self.enabled {
            return fori_core::verify_file(&path, &metadata, &self.original);
        }
        let version = b"core.repositoryformatversion";
        let pairs = [
            if self.upgrade { ReplaceAll(version, Some(b"1")) } else { Check(version) },
            ReplaceAll(b"extensions.relativeWorktrees", Some(b"true")),
        ];
        let request = Request::Batch { path: &path, expected: &ctx.repo.config, pairs: &pairs, series: None };
        let timeout = ctx.repo.config.integer("core.configlocktimeout", 1000)?;
        let display = path.strip_prefix(&ctx.cwd).unwrap_or(&path);
        let result =
            crate::effects::config::apply_locked(&path, request, timeout, display, None, Some(&self.original))?;
        if result != Outcome::Changed {
            return Err(Error::invalid("cannot enable relative worktrees"));
        }
        Ok(())
    }
}

pub(super) fn links(relative: bool, root: &Path, dir: &Path) -> (Vec<u8>, Vec<u8>) {
    let link = root.join(".git");
    if relative {
        (crate::rev_parse::relative(dir, &link), crate::rev_parse::relative(root, dir))
    } else {
        (link.as_os_str().as_bytes().to_vec(), dir.as_os_str().as_bytes().to_vec())
    }
}

// A new checkout inherits worktree settings, but is never bare and must
// not inherit an explicit path pointing back at its creator's worktree.
fn inherited_config(ctx: &Context<'_>) -> Result<Option<Vec<u8>>> {
    use crate::config::{Matcher, Outcome, Request, edit};
    if !ctx.repo.config.boolean("extensions.worktreeconfig", false)? {
        return Ok(None);
    }
    let Some((config, mut bytes)) = super::per_tree_config(&ctx.repo.layout.git_dir)? else {
        return Ok(None);
    };
    for key in [b"core.bare".as_slice(), b"core.worktree"] {
        if key == b"core.bare" && !config.boolean("core.bare", false)? {
            continue;
        }
        let mut next = Vec::new();
        let request = Request::Pair { key, value: None, matcher: Matcher::Any, all: false, append: false };
        match edit::rewrite(&bytes, request, &mut next)? {
            Outcome::Changed => bytes = next,
            Outcome::Missing => (),
            Outcome::Multiple => return Err(Error::unsupported("multiple worktree config paths")),
        }
    }
    Ok(Some(bytes))
}

fn has_refs<H: HashKind>(store: &dyn RefStore<H>, prefix: &[u8]) -> Result<bool> {
    let mut page = fori_refs::RefPage::default();
    store.read_batch(fori_refs::Query::Prefix { prefix, after: None }, &mut page)?;
    Ok(page.rows().next().is_some())
}

// A peer can append a log without creating a ref. Only accept records the
// initial HEAD publication and reset could have written in this registration.
fn check_log_entry<H: HashKind>(
    name: &[u8],
    position: usize,
    entry: fori_refs::LogEntry<'_, H>,
    reset: Option<fori_core::Id<H>>,
    original_log: bool,
) -> Result<()> {
    let changed = || Error::invalid("new worktree reference log changed");
    let Some(id) = reset else {
        return if name == b"HEAD" { Ok(()) } else { Err(changed()) };
    };
    if id.is_null() || entry.new != id {
        return Err(changed());
    }
    let (fallback, label): (&[u8], &[u8]) = match (name, position) {
        (b"HEAD", 0) if entry.old.is_null() && entry.message.is_empty() => return Ok(()),
        (b"HEAD", 1) if entry.old == id => (b"reset: moving to HEAD", b": updating HEAD"),
        (b"ORIG_HEAD", 0) if original_log && entry.old.is_null() => {
            (b"reset: updating ORIG_HEAD", b": updating ORIG_HEAD")
        }
        _ => return Err(changed()),
    };
    let message = std::env::var_os("GIT_REFLOG_ACTION")
        .map_or_else(|| fallback.to_vec(), |action| [action.as_bytes(), label].concat());
    let words = message.split(u8::is_ascii_whitespace).filter(|w| !w.is_empty());
    if !words.eq(entry.message.split(|&b| b == b' ')) {
        return Err(changed());
    }
    Ok(())
}

// HEAD hooks can leave private state that reset --hard would overwrite or clear.
// Check only the new registration, never the shared refs or another worktree.
fn check_metadata<H: HashKind>(
    dir: &Path,
    refs_dir: &Path,
    storage: RefStorage,
    reset: Option<fori_core::Id<H>>,
    original_log: bool,
    config: Option<&[u8]>,
    patterns: Option<&[u8]>,
) -> Result<()> {
    let table = storage == RefStorage::Reftable;
    let mut unlisted = std::collections::HashSet::new();
    let mut dirs = vec![(dir, Path::new(""))];
    if refs_dir != dir {
        dirs.push((refs_dir, Path::new("")));
    }
    while let Some((base, subdir)) = dirs.pop() {
        let parent = base.join(subdir);
        let inspect = |e| Error::io("inspect new worktree metadata", &parent, e);
        for entry in fs::read_dir(&parent).map_err(inspect)? {
            let entry = entry.map_err(inspect)?;
            let kind = entry.file_type().map_err(inspect)?;
            let name = subdir.join(entry.file_name());
            let expected = match name.as_os_str().as_bytes() {
                b"refs" => Some("refs"),
                b"logs" if base == refs_dir && !table => Some("logs"),
                b"reftable" if base == refs_dir && table => Some("reftable"),
                b"info" if base == dir && patterns.is_some() => Some("info"),
                _ => None,
            };
            if let Some(child) = expected
                && kind.is_dir()
            {
                dirs.push((base, Path::new(child)));
                continue;
            }
            if kind.is_file() {
                let bytes = match name.as_os_str().as_bytes() {
                    b"commondir" | b"gitdir" | b"locked" if base == dir => continue,
                    b"HEAD" | b"reftable/tables.list" => continue,
                    b"logs/HEAD" if reset.is_none() => continue,
                    b"logs/HEAD" | b"logs/ORIG_HEAD" => {
                        let log_name = entry.file_name();
                        let (raw, _) = crate::bounded::Budget::new(1 << 20).regular_file(&entry.path())?;
                        // checked_entries skips short fragments; cleanup must preserve those too.
                        let lines = raw.split_inclusive(|&b| b == b'\n').count();
                        let log = fori_refs::Reflog::from_bytes(raw);
                        let mut seen = 0;
                        for row in log.checked_entries() {
                            check_log_entry(log_name.as_bytes(), seen, row?, reset, original_log)?;
                            seen += 1;
                        }
                        if lines != seen || seen == 0 {
                            return Err(Error::invalid("incomplete worktree reference log"));
                        }
                        continue;
                    }
                    b"refs/heads" if table || base != refs_dir => continue,
                    file if subdir == Path::new("reftable") && file.ends_with(b".ref") => {
                        unlisted.insert(entry.file_name().as_bytes().to_vec());
                        continue;
                    }
                    b"index" if base == dir && reset.is_some() => continue,
                    b"ORIG_HEAD" if base == refs_dir && !table && reset.is_some_and(|id| !id.is_null()) => continue,
                    b"config.worktree" if base == dir => config,
                    b"info/sparse-checkout" => patterns,
                    _ => None,
                };
                if let Some(bytes) = bytes {
                    fori_core::verify_file(&entry.path(), &entry.metadata().map_err(inspect)?, bytes)?;
                    continue;
                }
            }
            return Err(Error::invalid(format!("unexpected worktree metadata: {}", entry.path().display())));
        }
    }
    if table {
        // A single private table may contain a peer's refs as well as HEAD.
        let local = fori_refs::Reftable::<H>::new(refs_dir);
        // An unpublished peer table is invisible to the reference query.
        if !unlisted.is_empty() {
            local.verify(refs_dir, |name| {
                unlisted.remove(name);
            })?;
            if !unlisted.is_empty() {
                return Err(Error::invalid("new worktree has unlisted reference tables"));
            }
        }
        // A resolved page omits symbolic refs whose targets do not exist yet.
        local.visit_local(
            |name, target| match (name, target) {
                (b"HEAD", _) => Ok(()),
                (b"ORIG_HEAD", fori_refs::Target::Direct(id, _)) if Some(*id) == reset => Ok(()),
                _ => Err(Error::invalid("new worktree has private references")),
            },
            |name, position, entry| check_log_entry(name, position, entry, reset, original_log),
        )?;
    }
    Ok(())
}

// Only guard names reset is about to replace. A hook may legitimately add
// unrelated private refs or stage changes in the new worktree.
fn check_cleanup<H: HashKind>(dir: &Path, store: &dyn RefStore<H>, before_orig: bool) -> Result<()> {
    for name in ["SQUASH_MSG", "MERGE_HEAD", "MERGE_LABELS", "MERGE_RR", "MERGE_MSG", "MERGE_MODE"] {
        let path = dir.join(name);
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("inspect new worktree merge state", &path, e)),
            Ok(_) => return Err(Error::invalid(format!("new worktree has {name}"))),
        }
    }
    if store.read(RefName::new(b"AUTO_MERGE")?)?.is_some()
        || before_orig && store.read(RefName::new(b"ORIG_HEAD")?)?.is_some()
    {
        return Err(Error::invalid("new worktree has pending reset references"));
    }
    Ok(())
}

// Return whether reset installed the expected ORIG_HEAD and could have logged it.
fn check_failed_checkout<H: HashKind>(
    store: &dyn RefStore<H>,
    objects: &fori_odb::ObjectStore<H>,
    id: fori_core::Id<H>,
    path: &Path,
) -> Result<bool> {
    let original = store.read(RefName::new(b"ORIG_HEAD")?)?;
    if let Some(orig) = &original
        && !matches!(orig, fori_refs::Target::Direct(actual, _) if *actual == id)
    {
        return Err(Error::invalid("new worktree ORIG_HEAD changed"));
    }
    for prefix in [b"refs/worktree/".as_slice(), b"refs/bisect/", b"refs/rewritten/"] {
        if has_refs(store, prefix)? {
            return Err(Error::invalid("new worktree has private references"));
        }
    }
    let snapshot = crate::stage::Snapshot::<H>::read(path)?;
    if snapshot.metadata.is_some() {
        let tree = (!id.is_null()).then(|| revision::tree(objects, id, &mut Vec::new())).transpose()?;
        fori_diff::staged(&crate::show::Trees::new(objects), tree, &snapshot.index, fori_diff::Intent::Show, |_| {
            Err(Error::invalid("new worktree has staged changes"))
        })?;
    }
    if !snapshot.unchanged(path) {
        return Err(Error::invalid("new worktree index changed"));
    }
    Ok(original.is_some())
}

fn orphan_hint(ctx: &Context<'_>, branch: Option<&OsStr>, path: &std::path::Path) -> Result<()> {
    if !ctx.repo.config.boolean("advice.worktreeaddorphan", true)? {
        return Ok(());
    }
    let path = path.strip_prefix(&ctx.cwd).unwrap_or(path);
    let flag = branch.map(|b| format!(" -b {}", b.to_string_lossy())).unwrap_or_default();
    eprintln!("hint: If you meant to create a worktree containing a new unborn branch");
    eprintln!("hint: (branch with no commits) for this repository, you can do so");
    eprintln!(
        "hint: using the --orphan flag:\nhint:\nhint:     git worktree add --orphan{flag} {}\nhint:",
        path.display()
    );
    if ctx.repo.config.get("advice.worktreeaddorphan").is_none() {
        eprintln!("hint: Disable this message with \"git config set --global advice.worktreeAddOrphan false\"");
    }
    Ok(())
}

// Validate the literal branch before either branch creation or forced retirement.
fn new_branch<H: HashKind>(ctx: &Context<'_>, store: &dyn RefStore<H>, name: &OsStr, replace: bool) -> Result<Vec<u8>> {
    let full = [b"refs/heads/".as_slice(), name.as_bytes()].concat();
    if name == "HEAD" || name.as_bytes().starts_with(b"-") || RefName::new(&full).is_err() {
        let mut message = format!("'{}' is not a valid branch name", name.to_string_lossy());
        if crate::advice(&ctx.repo.config, "advice.refsyntax")? {
            message.push_str("\nhint: See 'git help check-ref-format'");
            if ctx.repo.config.raw("advice.refsyntax").is_none() {
                message
                    .push_str("\nhint: Disable this message with \"git config set --global advice.refSyntax false\"");
            }
        }
        return Err(Error::invalid(message));
    }
    if !replace && store.read(RefName::new(&full)?)?.is_some() {
        return Err(Error::invalid(format!("a branch named '{}' already exists", name.to_string_lossy())));
    }
    Ok(full)
}

// Only the registration ID is sanitized, never the checkout path or branch.
fn registration_name(basename: &OsStr) -> Vec<u8> {
    let mut name = Vec::new();
    for &byte in basename.as_bytes() {
        match byte {
            b'.' if name.last() == Some(&b'.') => continue,
            b'{' if name.last() == Some(&b'@') => name.push(b'-'),
            0..=32 | 127 | b'~' | b'^' | b':' | b'?' | b'*' | b'[' | b'\\' => name.push(b'-'),
            _ => name.push(byte),
        }
    }
    if let Some(first @ b'.') = name.first_mut() {
        *first = b'-';
    }
    while name.ends_with(b".lock") {
        name.truncate(name.len() - b".lock".len());
    }
    if name.ends_with(b".") {
        name.pop();
    }
    name
}

const USAGE: &str = "usage: git worktree add [-f] [--detach] [--checkout] [--lock [--reason <string>]]
                        [--orphan] [(-b | -B) <new-branch>] <path> [<commit-ish>]

    -f, --[no-]force      checkout <branch> even if already checked out in other worktree
    -b <branch>           create a new branch
    -B <branch>           create or reset a branch
    --[no-]orphan         create unborn branch
    -d, --[no-]detach     detach HEAD at named commit
    --[no-]checkout       populate the new working tree
    --[no-]lock           keep the new working tree locked
    --[no-]reason <string>
                          reason for locking
    -q, --[no-]quiet      suppress progress reporting
    --[no-]track          set up tracking mode (see git-branch(1))
    --[no-]guess-remote   try to match the new branch name with a remote-tracking branch
    --[no-]relative-paths use relative paths for worktrees

";

fn usage() -> Result<ExitStatus> {
    eprint!("{USAGE}");
    Ok(ExitStatus::Usage)
}

// A ref ahead of refs/heads in revision order will still win after branch creation.
fn shadow<H: HashKind>(store: &dyn RefStore<H>, name: &[u8]) -> Result<Option<fori_core::Id<H>>> {
    for &(prefix, suffix) in revision::REF_RULES {
        if prefix == b"refs/heads/" {
            break;
        }
        let candidate = [prefix, name, suffix].concat();
        if let Some(reference) = revision::ref_candidate(&candidate)
            && let Some(id) = store.resolve(reference)?.id
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn checked_commit<H: HashKind>(
    ctx: &Context<'_>,
    objects: &fori_odb::ObjectStore<H>,
    id: fori_core::Id<H>,
    checkout: bool,
) -> Result<fori_core::Id<H>> {
    let commit =
        fori_history::peel(objects, id, fori_history::Peel::To(fori_core::ObjectKind::Commit), &mut Vec::new())?.0;
    if checkout {
        let tree = revision::tree(objects, commit, &mut Vec::new())?;
        crate::checkout_index::preflight_tree(ctx, objects, tree)?;
    }
    Ok(commit)
}

pub(super) fn run<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let (mut detach, mut replace, mut checkout, mut quiet) = (false, false, true, false);
    let mut create = None;
    let mut operands = Vec::new();
    let mut conflicting_branches = false;
    let mut locked = false;
    let mut orphan = false;
    let mut force = 0u8;
    let mut reason = None;
    let mut track = None;
    let mut guess = ctx.repo.config.boolean("worktree.guessremote", false)?;
    let mut relative = ctx.repo.config.boolean("worktree.userelativepaths", false)?;
    let mut args = args.iter();
    let mut help = || {
        ctx.out.write_all(USAGE.as_bytes()).map_err(super::output_error)?;
        Ok(ExitStatus::Success)
    };
    while let Some(arg) = args.next() {
        match arg.as_bytes() {
            b"--" | b"--end-of-options" => {
                operands.extend(args);
                break;
            }
            b"--help-all" => return help(),
            [b'-', b'-', long @ ..] => {
                let mut parts = long.splitn(2, |&b| b == b'=');
                let name = parts.next().unwrap_or_default();
                let value = parts.next();
                let key = name.strip_prefix(b"no-").unwrap_or(name);
                let positive = key == name;
                let prefix = if positive { "" } else { "no-" };
                let mut matches = [
                    "force",
                    "orphan",
                    "detach",
                    "checkout",
                    "lock",
                    "reason",
                    "quiet",
                    "track",
                    "guess-remote",
                    "relative-paths",
                ]
                .into_iter()
                .filter(|option| !key.is_empty() && option.as_bytes().starts_with(key));
                let Some(option) = matches.next() else {
                    eprintln!("error: unknown option `{}'", String::from_utf8_lossy(long));
                    return usage();
                };
                if let Some(other) = matches.next() {
                    eprintln!(
                        "error: ambiguous option: {} (could be --{prefix}{option} or --{prefix}{other})",
                        String::from_utf8_lossy(long)
                    );
                    return usage();
                }
                if option == "reason" && positive {
                    let Some(text) = value.or_else(|| args.next().map(|arg| arg.as_bytes())) else {
                        eprintln!("error: option `reason' requires a value");
                        return Ok(ExitStatus::Usage);
                    };
                    reason = Some(text);
                    continue;
                }
                if value.is_some() {
                    eprintln!("error: option `{prefix}{option}' takes no value");
                    return Ok(ExitStatus::Usage);
                }
                match option {
                    "force" => force = if positive { force.saturating_add(1) } else { 0 },
                    "orphan" => orphan = positive,
                    "detach" => detach = positive,
                    "checkout" => checkout = positive,
                    "lock" => locked = positive,
                    "reason" => reason = None,
                    "quiet" => quiet = positive,
                    "track" => track = Some(OsString::from(if positive { "--track" } else { "--no-track" })),
                    "guess-remote" => guess = positive,
                    "relative-paths" => relative = positive,
                    _ => return usage(),
                }
            }
            [b'-', flags @ ..] if !flags.is_empty() => {
                for (i, &flag) in flags.iter().enumerate() {
                    match flag {
                        b'h' => return help(),
                        b'q' => quiet = true,
                        b'd' => detach = true,
                        b'f' => force = force.saturating_add(1),
                        b'b' | b'B' => {
                            conflicting_branches |= create.is_some() && replace != (flag == b'B');
                            replace = flag == b'B';
                            let tail = &flags[i + 1..];
                            create = if tail.is_empty() {
                                args.next().map(OsString::as_os_str)
                            } else {
                                Some(OsStr::from_bytes(tail))
                            };
                            if create.is_none() {
                                eprintln!("error: switch `{}' requires a value", char::from(flag));
                                return Ok(ExitStatus::Usage);
                            }
                            break;
                        }
                        _ => {
                            eprintln!("error: unknown switch `{}'", char::from(flag));
                            return usage();
                        }
                    }
                }
            }
            _ => operands.push(arg),
        }
    }
    if conflicting_branches || detach && create.is_some() {
        return Err(Error::invalid("options '-b', '-B', and '--detach' cannot be used together"));
    }
    if orphan {
        for (active, flag) in [(detach, "--detach"), (track.is_some(), "--track"), (!checkout, "--no-checkout")] {
            if active {
                return Err(Error::invalid(format!("options '--orphan' and '{flag}' cannot be used together")));
            }
        }
        if operands.len() == 2 {
            return Err(Error::invalid("option '--orphan' and commit-ish cannot be used together"));
        }
    }
    if reason.is_some() && !locked {
        return Err(Error::invalid("the option '--reason' requires '--lock'"));
    }
    let [input, rest @ ..] = operands.as_slice() else { return usage() };
    if rest.len() > 1 {
        return usage();
    }
    let mut rev = rest.first().map(|arg| arg.as_os_str());
    // Path::file_name skips a final dot, but Git uses it as the proposed branch.
    let basename =
        OsStr::from_bytes(input.as_bytes().rsplit(|&b| b == b'/').find(|s| !s.is_empty()).unwrap_or_default());
    let mut path = ctx.cwd.join(input);
    // A trailing slash or /. must not make symlink_metadata follow the last symlink.
    if let Some(leaf) = path.file_name() {
        path = path.with_file_name(leaf);
    }
    let mut format = link_format(ctx, relative)?;
    let inherited = inherited_config(ctx)?;
    let config = &ctx.repo.config;
    // Read before creating the branch or registration. The child must use
    // its own copy even when the caller requested --no-checkout.
    let patterns = if config.boolean("core.sparsecheckout", false)? {
        let info = ctx.repo.layout.git_dir.join("info");
        let path = info.join("sparse-checkout");
        if orphan
            || !info.symlink_metadata().is_ok_and(|m| m.is_dir())
            || !path.symlink_metadata().is_ok_and(|m| m.is_file())
            || config.boolean("index.sparse", false)? && config.boolean("core.splitindex", false)?
        {
            return Err(Error::unsupported("worktree add sparse configuration"));
        }
        Some(crate::sparse_checkout::read_rules(&path)?)
    } else {
        None
    };
    if ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"].iter().any(|k| std::env::var_os(k).is_some()) {
        return Err(Error::unsupported("worktree environment overrides"));
    }
    let store = refs::store::<H>(ctx)?;
    if rev == Some(OsStr::new("-")) {
        rev = Some(OsStr::new("@{-1}"));
    }
    let mut start = rev.unwrap_or(OsStr::new("HEAD"));
    let mut branch_name = None;
    let mut branch_target = None;
    let explicit_branch = create;
    let remote;
    let previous;
    if !detach && create.is_none() && !orphan {
        let mut short = rev.unwrap_or(basename);
        // Only a complete previous-checkout selector can name an attached branch.
        if rev.is_some()
            && let Some(digits) = short.as_bytes().strip_prefix(b"@{-").and_then(|s| s.strip_suffix(b"}"))
            && let Some(n) = revision::number(digits).ok().and_then(|n| n.checked_sub(1))
        {
            previous = crate::refs::previous_in(&*store, n)?
                .ok_or_else(|| Error::invalid(format!("invalid reference: {}", short.to_string_lossy())))?;
            short = OsStr::from_bytes(&previous);
            start = short;
        }
        let full = [b"refs/heads/".as_slice(), short.as_bytes()].concat();
        let local = RefName::new(&full).ok().map(|name| store.resolve(name)).transpose()?;
        if let Some(target) = local.filter(|target| target.id.is_some()) {
            start = short;
            branch_target = Some(target);
            branch_name = Some(full);
        } else if (rev.is_some() || guess)
            && rev.is_none_or(|arg| arg == short)
            && let Some(found) = crate::switch::remote_for(
                ctx,
                &*store,
                short.as_bytes(),
                rev.is_none(),
                (!quiet).then_some(input.as_os_str()),
            )?
        {
            remote = found;
            start = OsStr::from_bytes(&remote);
            create = Some(short);
        } else if rev.is_none() {
            create = Some(basename);
        }
    }
    if !orphan && start == "HEAD" && store.resolve(RefName::new(b"HEAD")?)?.id.is_none() {
        let local = has_refs(&*store, b"refs/heads/")?;
        if local && !quiet {
            eprintln!("warning: HEAD points to an invalid (or orphaned) reference.\n");
        }
        let check_remote = !local && !detach && rev.is_none() && explicit_branch.is_none() && guess;
        let fetched = check_remote && has_refs(&*store, b"refs/remotes/")?;
        if check_remote
            && !fetched
            && force == 0
            && ctx
                .repo
                .config
                .entries()
                .any(|(_, key, _)| key.starts_with(b"remote.") && (key.ends_with(b".url") || key.ends_with(b".fetch")))
        {
            return Err(Error::invalid(
                "No local or remote refs exist despite at least one remote\npresent, stopping; use 'add -f' to override or fetch a remote first",
            ));
        }
        if local || fetched || detach || rev.is_some() {
            if !quiet && rev.is_none() {
                orphan_hint(ctx, explicit_branch, &path)?;
            }
            return Err(Error::invalid("invalid reference: HEAD"));
        }
        if !quiet {
            eprintln!("No possible source branch, inferring '--orphan'");
        }
        if track.is_some() {
            return Err(Error::invalid("options '--orphan' and '--track' cannot be used together"));
        }
        if !checkout {
            return Err(Error::invalid("options '--orphan' and '--no-checkout' cannot be used together"));
        }
        orphan = true;
    }
    let layout = &ctx.repo.layout;
    if layout.ref_payload.is_some() {
        if replace || force != 0 {
            return Err(Error::unsupported("forced alternate worktree registration or branch reset"));
        }
        let destination = super::resolve_root(&path)?;
        if destination.starts_with(layout.ref_dirs().1) || destination.starts_with(&layout.common_dir) {
            return Err(Error::unsupported("worktree inside repository metadata"));
        }
    }
    let mut objects = ctx.objects::<H>()?;
    let label = rev.unwrap_or(start);
    let warn = || {
        let base = label.as_bytes().split(|b| matches!(b, b'^' | b'~')).next().unwrap_or_default();
        eprintln!("warning: refname '{}' is ambiguous.", String::from_utf8_lossy(base));
    };
    let mut ambiguous_start = false;
    let mut ambiguous_checkout = false;
    let mut hook_id = None;
    let mut id = if orphan {
        create.get_or_insert(basename);
        crate::effects::index::check_write_config(ctx)?;
        fori_core::Id::null()
    } else {
        let expanded = create.is_none() && label != start;
        let (resolved, ambiguous) =
            revision::parse_named::<H>(ctx, start.as_bytes(), revision::ambiguity::Hint::Any, !expanded, &mut false)
                .map_err(|e| match e.reason() {
                    fori_core::Reason::Invalid(reason) if reason == "Needed a single revision" => {
                        Error::invalid(format!("invalid reference: {}", label.to_string_lossy()))
                    }
                    _ => e,
                })?;
        // A suffix such as ^0 selects an object, not a branch name.
        ambiguous_start = create.is_some() && ambiguous && resolved.name.is_some();
        ambiguous_checkout = create.is_none() && ambiguous;
        if ambiguous_checkout && expanded {
            warn();
        }
        if ambiguous_checkout && rev.is_some() && !detach {
            warn();
        }
        // The hook observes the revision lookup, but reset reads the attached HEAD.
        let tip = branch_target.as_ref().and_then(|target| target.id).unwrap_or(resolved.id);
        if tip != resolved.id {
            hook_id = Some(checked_commit(ctx, &objects, resolved.id, false)?);
        }
        checked_commit(ctx, &objects, tip, checkout)?
    };
    let shadowed = if let Some(name) = create.filter(|_| !orphan) { shadow(&*store, name.as_bytes())? } else { None };
    let warn_shadowed = shadowed.is_some() && config.boolean("core.warnambiguousrefs", true)?;
    if let Some(other) = shadowed {
        hook_id = Some(checked_commit(ctx, &objects, other, false)?);
    }
    let committer = ctx.repo.config.reflog_ident()?;
    let policy = ctx.repo.policies()?;
    let (loose, packed, table, factor, sync) = (
        policy.loose_timeout,
        policy.packed_timeout,
        policy.table_timeout,
        policy.geometric_factor,
        policy.storage.fsync_reference.then_some(policy.storage.fsync_method),
    );
    if !quiet {
        let short = |id: fori_core::Id<H>| -> Result<String> {
            let hex = id.hex();
            let n = revision::minimum(&ctx.repo.config, &objects)?;
            Ok(String::from_utf8_lossy(revision::abbreviated(&objects, id, &hex, n)?).into_owned())
        };
        if let Some(name) = create {
            let full = [b"refs/heads/".as_slice(), name.as_bytes()].concat();
            let old =
                if replace && let Ok(reference) = RefName::new(&full) { store.resolve(reference)?.id } else { None };
            if old.is_some() && warn_shadowed {
                eprintln!("warning: refname '{}' is ambiguous.", name.to_string_lossy());
            }
            if replace && let Some(old) = hook_id.or(old) {
                eprintln!("Preparing worktree (resetting branch '{}'; was at {})", name.to_string_lossy(), short(old)?);
            } else {
                eprintln!("Preparing worktree (new branch '{}')", name.to_string_lossy());
            }
        } else if branch_name.is_some() {
            eprintln!("Preparing worktree (checking out '{}')", label.to_string_lossy());
        } else {
            if ambiguous_checkout {
                warn();
            }
            eprintln!("Preparing worktree (detached HEAD {})", short(id)?);
        }
    }
    if track.is_some() && create.is_none() {
        return Err(Error::invalid("--[no-]track can only be used if a new branch is created"));
    }
    let trees = super::registrations(ctx)?;
    if force == 0
        && let Some(full) = &branch_name
    {
        super::check_branch_in(&*store, full, &trees, None)?;
    }
    if ambiguous_checkout {
        warn();
    }
    if let Some(name) = create
        && !orphan
    {
        if start.as_bytes().starts_with(b"-") {
            return Err(Error::invalid("invalid worktree branch argument"));
        }
        match new_branch(ctx, &*store, name, replace) {
            Ok(full) => branch_name = Some(full),
            Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(_)) => {
                // Git reports a failed branch subcommand as -1.
                eprintln!("fatal: {e}");
                return Ok(ExitStatus::Code(255));
            }
            Err(e) => return Err(e),
        }
        if ambiguous_start {
            eprintln!("warning: refname '{}' is ambiguous.", start.to_string_lossy());
            eprintln!("fatal: ambiguous object name: '{}'", start.to_string_lossy());
            return Ok(ExitStatus::Code(255));
        }
    }
    if input.is_empty() {
        return Err(Error::invalid("invalid path ''"));
    }
    let mut candidate = super::manage::Candidate::check(ctx, &trees, &path, force, "add", Path::new(input))?;
    let parent = path.parent().ok_or_else(|| Error::invalid("invalid worktree parent"))?;
    let leaf = path.file_name().ok_or_else(|| Error::invalid("invalid worktree name"))?;
    let registration = registration_name(basename);
    if leaf.as_bytes().eq_ignore_ascii_case(b".git")
        || leaf.as_bytes().iter().any(u8::is_ascii_control)
        || registration.is_empty()
    {
        return Err(Error::unsupported("unsafe worktree name"));
    }
    let stage = checkout && !orphan;
    if orphan {
        branch_name = Some(new_branch(ctx, &*store, create.unwrap_or(basename), false)?);
    } else if let Some(name) = create {
        let mut branch_args = Vec::new();
        if let Some(option) = track {
            branch_args.push(option);
        }
        if quiet {
            branch_args.push(OsString::from("-q"));
        }
        if replace {
            branch_args.push(OsString::from("-f"));
        }
        branch_args.push(name.to_owned());
        branch_args.push(start.to_owned());
        if format.as_ref().is_some_and(|plan| plan.enabled.is_none()) {
            // Check lock availability before creating or resetting a branch.
            crate::config::set_local_checked(ctx, &[crate::config::LocalPair::Check(b"core.repositoryformatversion")])?;
        }
        candidate.verify_add(&ctx.repo.layout, stage, parent)?;
        let status = branch::run(ctx, &branch_args)?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
        // Branch hooks can claim the checkout or change the branch before add resumes.
        let current = super::registrations(ctx)?;
        candidate.check_registration(&trees, &current)?;
        let full = branch_name.as_deref().ok_or_else(|| Error::invalid("missing worktree branch"))?;
        let fresh = refs::store::<H>(ctx)?;
        if force == 0 {
            super::check_branch_in(&*fresh, full, &current, None)?;
        }
        let target = fresh.resolve(RefName::new(full)?)?;
        let tip = target.id.ok_or_else(|| Error::invalid(format!("invalid reference: {}", name.to_string_lossy())))?;
        if tip != id {
            objects = ctx.objects::<H>()?;
            id = checked_commit(ctx, &objects, tip, checkout)
                .map_err(|e| Error::invalid(format!("cannot check out changed worktree branch: {e}")))?;
        }
        branch_target = Some(target);
        if shadow(&*fresh, name.as_bytes())? != shadowed {
            return Err(Error::invalid("worktree revision changed during branch creation"));
        }
        if warn_shadowed {
            eprintln!("warning: refname '{}' is ambiguous.", name.to_string_lossy());
        }
        // Tracking configuration can legitimately change the common file.
        format = link_format(ctx, relative)?;
    }
    let common = &ctx.repo.layout.common_dir;
    let stale = candidate.reserve()?;
    let verify = || candidate.verify_add(&ctx.repo.layout, stage, parent);
    // The linked HEAD can still name the same branch after a peer moves or redirects it.
    let check_branch = |fresh: &dyn RefStore<H>, name: RefName<'_>| -> Result<()> {
        let changed = if let Some(saved) = &branch_target {
            let now = fresh.resolve(name)?;
            now.name != saved.name || now.id != saved.id
        } else {
            // An orphan branch must still be unborn.
            fresh.read(name)?.is_some()
        };
        if changed {
            return Err(Error::invalid("worktree branch changed during add"));
        }
        Ok(())
    };
    let verify_branch = || -> Result<()> {
        if let Some(full) = branch_name.as_deref() {
            check_branch(&*refs::store::<H>(ctx)?, RefName::new(full)?)?;
        }
        Ok(())
    };
    verify()?;
    if stale.is_some() {
        verify_branch()?;
    }
    if let Some(format) = format {
        format.enable(ctx)?;
    }
    if let Some(stale) = stale {
        stale.erase_if(|| {
            verify_branch()?;
            verify().map(drop)
        })?;
    }
    let reason = if locked { reason.unwrap_or(b"added with --lock") } else { b"initializing" };
    let mut pending = Pending::begin(common, OsStr::from_bytes(&registration), reason)?;
    let (existing, staging_parent) = verify()?;
    let reuse_root = existing.is_some();
    let root = pending.prepare(parent, &path, existing)?;
    drop(candidate);
    let link = root.join(".git");
    let (backlink, target) = links(relative, &root, pending.dir());
    pending.connect(link, &backlink, &target)?;
    let dir = pending.dir().to_owned();
    let (_, shared) = ctx.repo.layout.ref_dirs();
    let private = ctx.repo.layout.ref_payload.as_deref().map(|path| pending.alternate(shared, path)).transpose()?;
    let refs_dir = private.as_deref().unwrap_or(&dir);
    let storage = ctx.repo.layout.ref_storage;
    let initial = || check_metadata::<H>(&dir, refs_dir, storage, None, false, None, None);
    let child_store: Box<dyn RefStore<H>> = match storage {
        RefStorage::Files => {
            Box::new(fori_refs::Files::new(refs_dir, shared).with_lock_timeouts(loose, packed).with_fsync_method(sync))
        }
        RefStorage::Reftable => {
            pending.reftable(refs_dir)?;
            Box::new(
                fori_refs::Reftable::with_common_dir(refs_dir, shared)
                    .with_lock_timeout(table)
                    .with_geometric_factor(factor)
                    .with_fsync_method(sync),
            )
        }
    };
    let change = match branch_name.as_deref() {
        Some(name) => Change::Symbolic(RefName::new(name)?),
        None => Change::Set(id),
    };
    let edit = Edit {
        name: RefName::new(b"HEAD")?,
        change,
        expected: Expected::Missing,
        follow: Follow::NoDeref,
        message: b"",
    };
    let check_head = || match (change, child_store.read(edit.name)?) {
        (Change::Set(expected), Some(fori_refs::Target::Direct(actual, _))) if actual == expected => Ok(()),
        (Change::Symbolic(expected), Some(fori_refs::Target::Symbolic(actual))) if actual == expected.as_bytes() => {
            check_branch(&*child_store, expected)
        }
        _ => Err(Error::invalid("worktree HEAD changed during checkout")),
    };
    let check_initial = || {
        check_head()?;
        initial()
    };
    if let Err(error) = refs::publish_as(ctx, &*child_store, &[edit], &committer) {
        // Automatic compaction can fail after installing just the expected
        // HEAD in this empty, private registration. Prove that no hook or
        // peer added state before allowing the pending registration to drop.
        pending.check_checkout(true, || {
            if error.is_ref_published()
                && !error.is_required_compaction_failure()
                && storage == RefStorage::Reftable
                && refs_dir == dir
                && !orphan
            {
                check_initial()?;
                let log = child_store.reflog(edit.name)?;
                let mut entries = log.checked_entries();
                if let Some(row) = entries.next().transpose()? {
                    let mut identity = committer.rsplitn(3, |&b| b == b' ');
                    if !row.old.is_null()
                        || row.new != id
                        || !row.message.is_empty()
                        || identity.next() != Some(row.timezone)
                        || identity.next() != Some(row.timestamp.to_string().as_bytes())
                        || identity.next() != Some(row.committer)
                        || entries.next().is_some()
                    {
                        return Err(Error::invalid("new worktree HEAD log changed"));
                    }
                }
                return Ok(());
            }
            if error.is_ref_published() || child_store.read(edit.name)?.is_some() {
                return Err(Error::invalid(format!("worktree HEAD published despite failure: {error}")));
            }
            initial()?;
            if child_store.reflog_exists(edit.name)? {
                return Err(Error::invalid("unpublished worktree has a HEAD log"));
            }
            Ok(())
        })?;
        return Err(error);
    }
    pending.check_checkout(true, check_initial)?;
    if orphan {
        let before =
            fori_refs::Target::Symbolic(branch_name.clone().ok_or_else(|| Error::invalid("missing orphan branch"))?);
        if let Err(error) = refs::publish_observed(
            ctx,
            &*child_store,
            Edit { expected: Expected::Any, ..edit },
            &committer,
            Some(&before),
        ) {
            // HEAD was already visible. Cleanup could erase a peer's update or lock.
            pending.finish(true)?;
            eprintln!("error: incomplete worktree retained and locked at {}", root.display());
            return Err(error);
        }
        pending.check_checkout(true, check_initial)?;
    }
    if let Some(bytes) = &patterns {
        pending.sparse_patterns(bytes)?;
    }
    if let Some(bytes) = &inherited {
        pending.config(bytes)?;
    }
    if checkout {
        let repo = if let Some(refs_dir) = private.as_deref() {
            let repo = Repository::discover_with_ref_dirs(
                &root,
                &fori_repo::DiscoverOptions { overrides: &ctx.overrides, ..Default::default() },
            )?;
            if repo.layout.ref_dirs() != (refs_dir, shared) || repo.layout.ref_storage != ctx.repo.layout.ref_storage {
                return Err(Error::invalid("new worktree reference store changed"));
            }
            repo
        } else {
            Repository::discover(&root, &ctx.overrides)?
        };
        if repo.layout.git_dir != pending.dir() || repo.layout.worktree.as_ref() != Some(&root) {
            return Err(Error::invalid("new worktree registration changed"));
        }
        let mut child = Context {
            repo,
            out: ctx.out,
            cwd: root,
            optional_locks: ctx.optional_locks,
            overrides: ctx.overrides.clone(),
            git_dir: None,
            storage: Default::default(),
            author_env: None,
            paging: false,
        };
        let before_cleanup = |pending: &mut Pending, before_orig| {
            pending.check_checkout(false, || {
                check_head()?;
                check_cleanup(&dir, &*child_store, before_orig)
            })
        };
        let mut verified_index = None;
        let mut check_after = |pending: &mut Pending, child: &Context<'_>, failed: bool| {
            pending.check_checkout(false, || {
                check_head()?;
                let original_log = failed
                    && check_failed_checkout(&*child_store, &objects, id, &child.repo.layout.index_file)?
                    && refs::log_policy(child)? == fori_refs::LogPolicy::Always;
                // Orphan setup runs the index hook before clearing private merge state.
                if failed || orphan {
                    check_metadata(
                        &dir,
                        refs_dir,
                        storage,
                        Some(id),
                        original_log,
                        inherited.as_deref(),
                        patterns.as_deref(),
                    )?;
                } else {
                    verified_index = check_result_index::<H>(&child.repo.layout.index_file, None)?;
                }
                Ok(())
            })
        };
        if orphan {
            let empty = fori_core::hash_object::<H>(fori_core::ObjectKind::Tree, b"")?;
            let transition = crate::switch::transition(
                &child,
                &objects,
                None,
                empty,
                (crate::switch::Operation::Discard, crate::switch::Ignored::Overwrite),
                true,
            );
            check_after(&mut pending, &child, transition.is_err())?;
            transition?;
            let cleared = crate::switch::clear_after_switch(&child, &*child_store, &committer, false, || {
                before_cleanup(&mut pending, false)
            });
            check_after(&mut pending, &child, cleared.is_err())?;
            cleared?;
        } else {
            let mut options = vec![OsString::from("--hard"), OsString::from("--no-recurse-submodules")];
            if quiet {
                options.push(OsString::from("-q"));
            }
            let private = crate::effects::claim::Claimed::create(staging_parent)?;
            let status: Result<_> = (|| {
                let staged = private.checkout()?;
                child.repo.layout.worktree = Some(staged.path().to_owned());
                let clone_from = (cfg!(any(target_os = "macos", target_os = "linux"))
                    && !reuse_root
                    && ctx.repo.config.boolean("fori.worktreeclone", false).unwrap_or(false))
                .then_some((&ctx.repo, &private));
                let status = reset::worktree::<H>(
                    &mut child,
                    &options,
                    reset::WorktreeAdd {
                        check: &mut |before_orig| before_cleanup(&mut pending, before_orig),
                        clone_from,
                    },
                );
                child.repo.layout.worktree = Some(child.cwd.clone());
                // Even a failed reset may have published its index and run post-index-change.
                check_after(&mut pending, &child, !matches!(status, Ok(ExitStatus::Success)))?;
                let status = status?;
                if status == ExitStatus::Success {
                    // Moving individual entries into an existing directory changes their ctimes.
                    let index = reuse_root.then(|| crate::effects::index::LockedIndex::<H>::take(&child)).transpose();
                    if index.is_err() {
                        // A hook may have replaced the index after reset wrote it.
                        check_after(&mut pending, &child, true)?;
                    }
                    let index = index?;
                    pending.publish_checkout(staged)?;
                    if let Some(index) = index {
                        let base = index.base();
                        let scan = fori_work::scan(&child.repo, &base.index, fori_work::Untracked::No)?;
                        let (_, updates) = crate::status::refresh_after(
                            &child,
                            base,
                            &objects,
                            &scan,
                            Some(crate::status::Refresh::Checkout),
                            |_, _, _, _| {},
                            || Ok(()),
                        )?;
                        if !updates.is_empty() {
                            index.check(&child, updates)?.publish_sparse(&child, None, || Ok(Vec::new()))?;
                        }
                    }
                }
                Ok(status)
            })();
            private.release_container();
            let status = status?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
            // A refresh hook in a reused directory runs after publication.
            // Keep the identity verified by finish across post-checkout, too.
            let index = &child.repo.layout.index_file;
            let capture = || -> Result<_> {
                let pin = |path: &Path| {
                    fori_core::open_parent_nofollow(path).map_err(|e| Error::io("pin worktree directory", path, e))
                };
                let mut paths = vec![child.cwd.join(".git"), dir.join("gitdir"), dir.join("commondir")];
                if locked {
                    paths.push(dir.join("locked"));
                }
                if storage == RefStorage::Reftable || refs_dir != dir {
                    paths.extend([dir.join("HEAD"), dir.join("refs/heads")]);
                }
                let mut links = Vec::new();
                for path in paths {
                    let stamp = Stamp::get(&path)?.ok_or_else(|| Error::invalid("missing worktree metadata"))?;
                    links.push((path, stamp));
                }
                let before = check_result_index::<H>(index, verified_index)?;
                check_head()?;
                Ok((pin(&child.cwd)?, pin(&dir)?, links, before))
            };
            let (root_pin, admin_pin, links, before) = match capture() {
                Ok(result) => result,
                Err(error) => {
                    pending.finish(true)?;
                    return Err(Error::invalid(format!("{error}; worktree retained at {}", dir.display())));
                }
            };
            pending.finish(locked)?;
            let old = fori_core::Id::<H>::null().hex();
            let (_, code) =
                child.hook_status(Hook::WorktreeCheckout(old.as_str(), hook_id.unwrap_or(id).hex().as_str()))?;
            if code != 0 {
                return Ok(ExitStatus::Code(code));
            }
            if !unchanged(&child.cwd, &root_pin)
                || !unchanged(&dir, &admin_pin)
                || links.iter().any(|(path, stamp)| !stamp.matches(path))
            {
                return Err(Error::invalid("worktree registration changed after checkout"));
            }
            check_result_index::<H>(index, before)?;
            check_head()?;
            return Ok(ExitStatus::Success);
        }
    }
    pending.finish(locked)?;
    Ok(ExitStatus::Success)
}
