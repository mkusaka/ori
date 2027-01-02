mod change;
mod migrate;
mod verify;
use crate::{Context, ExitStatus, revision};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_refs::{Edit, Follow, RefName, RefStore, Target};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};
pub(crate) use verify::verify as verify_stores;

// Record each hop, not just the final spelling: a redirect can keep the same
// terminal ID and name. Packing a direct ref only changes its peel metadata.
#[derive(PartialEq)]
pub(super) struct Destination<H: HashKind> {
    id: Option<fori_core::Id<H>>,
    links: Vec<Vec<u8>>,
}

impl<H: HashKind> Destination<H> {
    pub(super) fn read(store: &dyn RefStore<H>, name: RefName<'_>, follow: Follow) -> Result<Self> {
        let mut links = Vec::new();
        let first = store.read_for_update(name)?;
        let id = match first {
            Some(Target::Direct(id, _)) => Some(id),
            None => None,
            Some(Target::Symbolic(next)) if follow == Follow::NoDeref => {
                links.push(next);
                None
            }
            Some(Target::Symbolic(_)) => {
                fori_refs::Resolved::follow(name, first, |next| {
                    links.push(next.as_bytes().to_vec());
                    store.read_for_update(next)
                })?
                .id
            }
        };
        Ok(Self { id, links })
    }
}

pub(super) fn publish_single<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn RefStore<H>,
    edit: Edit<'_, H>,
    log: bool,
    before: Result<Destination<H>>,
) -> Result<()> {
    // Preserve the caller's expected value and hook payload. Let preparation
    // diagnose broken refs as usual, but never publish after a failed read.
    let check = || {
        if before? != Destination::read(store, edit.name, edit.follow)? {
            return Err(Error::invalid("reference changed during operation"));
        }
        Ok(())
    };
    if matches!(edit.change, fori_refs::Change::Symbolic(_)) {
        crate::effects::refs::publish_with(ctx, store, &[edit], log, check)
    } else {
        crate::effects::refs::publish_named_with(ctx, store, edit, log, check)
    }
}

// Read-only callers distinguish an unresolvable name from a store or I/O error.
pub(super) fn unresolved(error: &Error) -> bool {
    match error.reason() {
        fori_core::Reason::Corrupt(msg) => {
            matches!(msg.as_ref(), "too many symbolic reference levels" | "broken loose reference")
        }
        fori_core::Reason::Invalid(msg) => msg == "invalid reference name",
        _ => false,
    }
}

pub(super) fn config_error(ctx: &Context<'_>, index: usize, source: &fori_repo::Source, key: &[u8]) -> Error {
    let key = String::from_utf8_lossy(key);
    if let (Some(file), Some(line)) = (&source.file, ctx.repo.config.entry_line(index)) {
        let file = ctx.repo.layout.worktree.as_ref().and_then(|root| file.strip_prefix(root).ok()).unwrap_or(file);
        return Error::invalid(format!("bad config variable '{key}' in file '{}' at line {line}", file.display()));
    }
    Error::invalid(format!("unable to parse '{key}' from command-line config"))
}

pub(super) fn required<'a>(
    ctx: &Context<'_>,
    index: usize,
    source: &fori_repo::Source,
    key: &[u8],
    value: Option<&'a [u8]>,
) -> Result<&'a [u8]> {
    value.ok_or_else(|| {
        eprintln!("error: missing value for '{}'", String::from_utf8_lossy(key));
        config_error(ctx, index, source, key)
    })
}

pub(super) fn color_setting(key: &[u8], value: Option<&[u8]>) -> Result<()> {
    if !value.is_some_and(|v| [b"auto".as_slice(), b"always", b"never"].iter().any(|word| v.eq_ignore_ascii_case(word)))
    {
        crate::transfer::config::boolean(key, value)?;
    }
    Ok(())
}

// Git's default config callback validates each occurrence, even if a later value replaces it.
pub(super) fn default_entry(
    ctx: &Context<'_>,
    index: usize,
    source: &fori_repo::Source,
    key: &[u8],
    value: Option<&[u8]>,
) -> Result<()> {
    match key {
        b"color.pager" | b"pager.color" => {
            crate::transfer::config::boolean(key, value)?;
        }
        b"branch.autosetupmerge" => crate::transfer::config::check_branch_default(source, key, value)?,
        b"branch.autosetuprebase" | b"push.default" => {
            crate::transfer::config::check_branch_default(source, key, value)
                .map_err(|_| config_error(ctx, index, source, key))?;
        }
        _ => (),
    }
    Ok(())
}

pub(super) fn default_config(ctx: &Context<'_>) -> Result<()> {
    for (index, (source, key, value)) in ctx.repo.config.entries().enumerate() {
        default_entry(ctx, index, source, key, value)?;
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Columns {
    mode: crate::column::Mode,
    explicit: bool,
}

impl Columns {
    pub(super) fn configure(
        &mut self,
        ctx: &Context<'_>,
        index: usize,
        source: &fori_repo::Source,
        key: &[u8],
        value: Option<&[u8]>,
    ) -> Result<()> {
        let name = String::from_utf8_lossy(key);
        let value = required(ctx, index, source, key, value)?;
        if !self.apply(value) {
            eprintln!("error: invalid {name} mode {}", String::from_utf8_lossy(value));
            return Err(config_error(ctx, index, source, key));
        }
        Ok(())
    }

    fn apply(&mut self, style: &[u8]) -> bool {
        if let Err(rest) = self.mode.reference(style, self.explicit) {
            eprintln!("error: unsupported option '{}'", String::from_utf8_lossy(rest));
            return false;
        }
        true
    }

    pub(super) fn option(&mut self, style: &[u8]) -> bool {
        self.explicit = true;
        self.apply(style)
    }

    pub(super) fn finish(&self, conflict: Option<&str>) -> Result<Option<crate::column::Mode>> {
        if let Some(flag) = conflict {
            if self.explicit && self.mode.enabled() {
                return Err(Error::invalid(format!("options '--column' and '{flag}' cannot be used together")));
            }
            return Ok(None);
        }
        Ok(self.mode.enabled().then_some(self.mode))
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match args.split_first() {
        Some((cmd, tail)) if cmd == "verify" => verify::run(ctx, tail),
        Some((cmd, tail)) if cmd == "migrate" => migrate::run(ctx, tail),
        Some((cmd, tail)) if cmd == "list" => crate::for_each_ref::list_command(ctx, tail, "refs list"),
        Some((cmd, tail)) if cmd == "optimize" => optimize(ctx, tail, "refs optimize", false),
        Some((cmd, tail)) if cmd == "exists" => crate::show_ref::exists(ctx, tail),
        Some((cmd, tail)) if cmd == "create" => change::run(ctx, change::Action::Create, tail),
        Some((cmd, tail)) if cmd == "update" => change::run(ctx, change::Action::Update, tail),
        Some((cmd, tail)) if cmd == "delete" => change::run(ctx, change::Action::Delete, tail),
        Some((cmd, tail)) if cmd == "rename" => change::run(ctx, change::Action::Rename, tail),
        Some(_) => Err(Error::unsupported("refs subcommand")),
        None => Ok(ExitStatus::Usage),
    }
}

#[derive(Default)]
struct Pack {
    all: bool,
    auto: bool,
    keep: bool,
    include: Vec<fori_repo::Pattern>,
    exclude: Vec<fori_repo::Pattern>,
}

pub(crate) fn pack(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    optimize(ctx, args, "pack-refs", false)
}

pub(super) fn pack_usage(out: &mut dyn std::io::Write, command: &str) -> Result<ExitStatus> {
    writeln!(
        out,
        "usage: git {command} [--all] [--no-prune] [--auto] [--include <pattern>] [--exclude <pattern>]

    --[no-]all            pack everything
    --[no-]prune          prune loose refs (default)
    --[no-]auto           auto-pack refs as needed
    --[no-]include <pattern>
                          references to include
    --[no-]exclude <pattern>
                          references to exclude\n"
    )
    .map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}

pub(crate) fn pack_maintenance(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    optimize(ctx, args, "pack-refs", true)
}

fn optimize(ctx: &mut Context<'_>, args: &[OsString], command: &str, maintenance: bool) -> Result<ExitStatus> {
    default_config(ctx)?;
    const FLAGS: &[&[u8]] = &[b"all", b"prune", b"auto", b"include", b"exclude"];
    let usage = || {
        pack_usage(&mut std::io::stderr().lock(), command)?;
        Ok(ExitStatus::Usage)
    };
    let mut options = Pack::default();
    let mut positional = false;
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        if matches!(arg, b"--" | b"--end-of-options") {
            positional |= args.next().is_some();
            break;
        }
        if matches!(arg, b"--help" | b"--help-all") || arg.starts_with(b"-h") {
            return pack_usage(ctx.out, command);
        }
        let Some(long) = arg.strip_prefix(b"--") else {
            if let Some(short @ [switch, ..]) = arg.strip_prefix(b"-") {
                if short.len() >= 3 && (short.starts_with(b"no-") || FLAGS.iter().any(|key| key.starts_with(short))) {
                    eprintln!("error: did you mean `--{}` (with two dashes)?", String::from_utf8_lossy(short));
                    return Ok(ExitStatus::Usage);
                }
                eprintln!("error: unknown switch `{}'", char::from(*switch));
                return usage();
            }
            positional = true;
            continue;
        };
        let Some((key, enabled)) = crate::options::long_option(long, FLAGS)? else { return usage() };
        let value = long.splitn(2, |&b| b == b'=').nth(1);
        if value.is_some() && (!enabled || !matches!(key, b"include" | b"exclude")) {
            let prefix = if enabled { "" } else { "no-" };
            eprintln!("error: option `{prefix}{}' takes no value", String::from_utf8_lossy(key));
            return Ok(ExitStatus::Usage);
        }
        match key {
            b"all" => options.all = enabled,
            b"auto" => options.auto = enabled,
            b"prune" => options.keep = !enabled,
            b"include" | b"exclude" => {
                let patterns = if key == b"include" { &mut options.include } else { &mut options.exclude };
                if !enabled {
                    patterns.clear();
                } else if let Some(glob) = value.or_else(|| args.next()) {
                    patterns.push(fori_repo::Pattern::new(glob, false, false));
                } else {
                    eprintln!("error: option `{}' requires a value", String::from_utf8_lossy(key));
                    return Ok(ExitStatus::Usage);
                }
            }
            _ => return usage(),
        }
    }
    if positional {
        return usage();
    }
    let tables = ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable;
    let retry = maintenance && tables && ctx.repo.config.raw("reftable.locktimeout").is_none();
    let start = std::time::Instant::now();
    let result = loop {
        let result = match ctx.repo.layout.format {
            Format::Sha1 => options.apply::<Sha1>(ctx),
            Format::Sha256 => options.apply::<Sha256>(ctx),
        };
        if !retry
            || !result.as_ref().is_err_and(|e| matches!(e.reason(), fori_core::Reason::Locked(_)))
            || start.elapsed() >= std::time::Duration::from_secs(1)
        {
            break result;
        }
        // The previous attempt released its list lock. A peer merging those tables
        // needs that lock before it can publish and release the member locks.
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    match result {
        Err(e)
            if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable
                && matches!(e.reason(), fori_core::Reason::Locked(_)) =>
        {
            eprintln!("error: unable to compact stack: data is locked: {e}");
            Ok(ExitStatus::Negative)
        }
        Err(e) if matches!(e.reason(),fori_core::Reason::Invalid(s) if s == "entry too large") => {
            eprintln!("error: unable to compact stack: entry too large");
            Ok(ExitStatus::Negative)
        }
        Err(e) => Err(e),
        Ok(()) => Ok(ExitStatus::Success),
    }
}

pub(super) fn pack_tip_present<H: HashKind>(
    objects: &fori_odb::ObjectStore<H>,
    name: &[u8],
    id: fori_core::Id<H>,
) -> Result<bool> {
    let found = objects.contains(&id)?;
    if !found {
        eprintln!("error: {} does not point to a valid object!", String::from_utf8_lossy(name));
    }
    Ok(found)
}

impl Pack {
    fn selected(&self, name: &[u8]) -> bool {
        !self.exclude.iter().any(|pattern| pattern.matches(name))
            && (self.all
                || (self.include.is_empty() && name.starts_with(b"refs/tags/"))
                || self.include.iter().any(|pattern| pattern.matches(name)))
    }

    fn apply<H: HashKind>(&self, ctx: &Context<'_>) -> Result<()> {
        use crate::effects::refs;
        if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Reftable {
            return refs::tables::<H>(ctx)?.optimize(self.auto);
        }
        let objects = ctx.objects::<H>()?;
        let mut buf = Vec::new();
        let files = refs::files::<H>(ctx)?;
        let present = |name: &[u8], id| pack_tip_present(&objects, name, id);
        // Packed-only rewrites need no loose object lookup. A first direct tip
        // can also appear after maintenance preflight, under the packed lock.
        let checked = std::cell::Cell::new(false);
        let check_tip = || -> Result<()> {
            if !checked.replace(true) {
                crate::gc::check_settings(ctx)?;
            }
            Ok(())
        };
        if self.auto
            && !files.pack_required_with(|name, id| {
                check_tip()?;
                Ok(present(name, id)? && self.selected(name))
            })?
        {
            return Ok(());
        }
        // Do not build hook input or rediscover hooks for every prune in an unhooked repository.
        let hooks = fori_repo::Hooks::new(&ctx.repo)?;
        let event = "reference-transaction";
        let active = hooks.configured(event)?.next().is_some() || hooks.find(event).is_some();
        let mut proposal = refs::Move::<H>::checked(ctx, &[], b"", fori_refs::LogPolicy::Existing)?;
        files.pack_checked(
            !self.keep,
            |name, id| {
                check_tip()?;
                // Selected tips are already checked by peeling. Git also diagnoses excluded tips.
                let selected = self.selected(name);
                if !selected {
                    present(name, id)?;
                }
                Ok(selected)
            },
            |id| refs::cached_peel(&objects, id, &mut buf),
            active.then(|| proposal.pack_hook()),
        )
    }
}

// Git checks sorted transaction names before the preparing hook, but retains
// operand order for hook input and messages. Only eligible deletions count.
pub(super) fn duplicate_deletion(names: &[crate::effects::refs::UnconditionalDelete]) -> bool {
    if names.is_sorted_by(|a, b| a.0 < b.0) {
        return false;
    }
    let mut sorted: Vec<_> = names.iter().map(|name| name.0.as_slice()).collect();
    sorted.sort_unstable();
    let Some(pair) = sorted.windows(2).find(|pair| pair[0] == pair[1]) else { return false };
    eprintln!(
        "error: could not delete references: multiple updates for ref '{}' not allowed",
        String::from_utf8_lossy(pair[0])
    );
    true
}

pub(crate) fn previous<H: HashKind>(ctx: &Context<'_>, count: usize) -> Result<Option<Vec<u8>>> {
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    previous_in(&*refs, count)
}

pub(super) fn previous_in<H: HashKind>(refs: &dyn fori_refs::RefStore<H>, count: usize) -> Result<Option<Vec<u8>>> {
    let head = RefName::new(b"HEAD")?;
    if !refs.reflog_exists(head)? {
        return Ok(None);
    }
    let log = refs.reflog(head)?;
    let mut moves = log.entries().rev().filter_map(|entry| {
        let tail = entry.message.strip_prefix(b"checkout: moving from ")?;
        let end = tail.windows(4).position(|w| w == b" to ")?;
        tail.get(..end)
    });
    Ok(moves.nth(count).map(<[u8]>::to_vec))
}

pub(crate) fn branch_name(ctx: &Context<'_>, input: &[u8]) -> Result<Vec<u8>> {
    let expanded = if let Some(digits) = input.strip_prefix(b"@{-").and_then(|s| s.strip_suffix(b"}"))
        && let Some(n) = revision::number(digits).ok().and_then(|n| n.checked_sub(1))
    {
        match ctx.repo.layout.format {
            Format::Sha1 => previous::<Sha1>(ctx, n)?,
            Format::Sha256 => previous::<Sha256>(ctx, n)?,
        }
    } else {
        None
    };
    let full = [b"refs/heads/".as_slice(), expanded.as_deref().unwrap_or(input)].concat();
    checked_branch(input, full)
}

pub(super) fn checked_branch(input: &[u8], full: Vec<u8>) -> Result<Vec<u8>> {
    if !valid_branch(input, &full) {
        return Err(Error::invalid(format!("'{}' is not a valid branch name", String::from_utf8_lossy(input))));
    }
    Ok(full)
}

fn valid_branch(input: &[u8], full: &[u8]) -> bool {
    !input.starts_with(b"-") && full != b"refs/heads/HEAD" && RefName::new(full).is_ok()
}

fn print_branch(out: &mut dyn std::io::Write, input: &[u8], full: &[u8]) -> Result<ExitStatus> {
    let Some(short) = full.strip_prefix(b"refs/heads/").filter(|_| valid_branch(input, full)) else {
        let message = [b"fatal: '".as_slice(), input, b"' is not a valid branch name\n"].concat();
        std::io::Write::write_all(&mut std::io::stderr().lock(), &message).map_err(crate::output_error)?;
        return Ok(ExitStatus::Fatal);
    };
    out.write_all(short).and_then(|()| out.write_all(b"\n")).map_err(crate::output_error)?;
    Ok(ExitStatus::Success)
}

pub(crate) fn check(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let [flag, value] = args
        && flag == "--branch"
    {
        let input = value.as_bytes();
        let full = if input.windows(2).any(|s| s == b"@{") {
            match ctx.repo.layout.format {
                Format::Sha1 => crate::branch::change::check_name::<Sha1>(ctx, input)?,
                Format::Sha256 => crate::branch::change::check_name::<Sha256>(ctx, input)?,
            }
        } else {
            Some([b"refs/heads/".as_slice(), input].concat())
        };
        return print_branch(ctx.out, input, full.as_deref().unwrap_or_default());
    }
    check_format(ctx.out, args)
}

pub(crate) fn standalone(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let [flag, value] = args
        && flag == "--branch"
    {
        let input = value.as_bytes();
        return print_branch(ctx.out, input, &[b"refs/heads/".as_slice(), input].concat());
    }
    check_format(ctx.out, args)
}

fn check_format(out: &mut dyn std::io::Write, args: &[OsString]) -> Result<ExitStatus> {
    let usage = || crate::help::usage_error(b"check-ref-format");
    let Some((value, options)) = args.split_last() else { return usage() };
    if value.as_bytes().starts_with(b"-") {
        return usage();
    }
    let (mut normalize, mut single, mut pattern) = (false, false, false);
    for option in options {
        match option.as_bytes() {
            b"--normalize" | b"--print" => normalize = true,
            b"--allow-onelevel" => single = true,
            b"--no-allow-onelevel" => single = false,
            b"--refspec-pattern" => pattern = true,
            _ => return usage(),
        }
    }
    let mut collapsed = Vec::new();
    let mut name = value.as_bytes();
    if normalize {
        for &byte in name {
            if byte != b'/' || (!collapsed.is_empty() && collapsed.last() != Some(&b'/')) {
                collapsed.push(byte);
            }
        }
        name = &collapsed;
    }
    let valid = match (pattern, single) {
        (true, true) => RefName::check_onelevel_pattern(name),
        (true, false) => RefName::check_pattern(name),
        (false, true) => RefName::new(name).map(drop),
        (false, false) => RefName::qualified(name).map(drop),
    };
    if valid.is_err() {
        return Ok(ExitStatus::Failure);
    }
    if normalize {
        out.write_all(name).and_then(|()| out.write_all(b"\n")).map_err(crate::output_error)?;
    }
    Ok(ExitStatus::Success)
}
