use crate::{
    Context, ExitStatus,
    effects::{
        hooks::{Hook, Outcome},
        refs,
    },
    ranges, revision,
    transfer::{
        self, config,
        map::Listing,
        refspec::{Mode, Spec},
        send::{self, Decision, Leases, Plan},
    },
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_net::{
    process::Family,
    session::push::{Rewrite, Status, Update},
};
use fori_odb::{ObjectStore, PackOptions};
use fori_refs::{Change, Edit, Follow, Next, Query, RefName, RefPage, RefStore};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
};

mod certificate;
mod children;
mod long;
mod plumbing;
mod upstream;
use certificate::Signing;
use children::{Recursion, parse as push_recursion};
pub(crate) use long::write_options;

/// One command can publish to several URLs, including nested remote groups.
#[derive(Default)]
struct Receipts {
    output: Vec<u8>,
    upstream: crate::config::LocalWrites,
}

#[derive(Clone, Default)]
struct Options<'a, H: HashKind> {
    signed: Signing,
    group_signing_conflict: bool,
    set_upstream: bool,
    multiple: bool,
    recursion: Recursion,
    preview: bool,
    depth: usize,
    receive: Option<&'a OsStr>,
    family: Option<Family>,
    plumbing: bool,
    tracking_remote: Option<&'a [u8]>,
    stdin: bool,
    stateless: bool,
    helper_status: bool,
    thin: bool,
    atomic: bool,
    dry: bool,
    force: bool,
    tags: bool,
    follow_tags: bool,
    auto: bool,
    rebase: bool,
    prune: bool,
    progress: Option<bool>,
    mirror: bool,
    all: bool,
    delete: bool,
    porcelain: bool,
    quiet: bool,
    verbosity: u8,
    transport: crate::colour::Palette,
    errors: crate::colour::Palette,
    no_verify: bool,
    includes: bool,
    leases: Leases<'a, H>,
    push_options: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run_mode(ctx, args, false)
}

pub(crate) fn send_pack(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run_mode(ctx, args, true)
}

fn run_mode(ctx: &mut Context<'_>, args: &[OsString], plumbing: bool) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => parse::<Sha1>(ctx, args, plumbing),
        Format::Sha256 => parse::<Sha256>(ctx, args, plumbing),
    }
}

fn parse<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString], plumbing: bool) -> Result<ExitStatus> {
    let mut opts = upstream::defaults::<H>(&ctx.repo.config, ctx.repo.layout.config_base(&ctx.cwd), plumbing)?;
    let mut push_options = Vec::new();
    let mut receiver_unset = false;
    let mut repo = None;
    let mut positional = Vec::new();
    let mut verbosity = 0i32;
    use crate::options::{Argument, Flags};
    if long::completion(ctx.out, args, plumbing)? {
        return Ok(ExitStatus::Success);
    }
    let typo_names = long::typo_names(args, plumbing);
    let mut args = Flags::with_dash_operand(args);
    loop {
        if args.path_typo(&typo_names) {
            return Ok(ExitStatus::Usage);
        }
        let Some(item) = args.next_with_end_of_options() else { break };
        let arg = match item {
            Argument::Operand(value) => {
                positional.push(value.as_bytes());
                continue;
            }
            Argument::Flag(arg) => arg,
        };
        if long::help(arg) {
            return crate::help::usage(ctx.out, if plumbing { b"send-pack" } else { b"push" });
        }
        let Some((arg, attached)) = long::resolve(arg, plumbing)? else {
            return Ok(ExitStatus::Code(129));
        };
        let mut missing = false;
        let mut value = || {
            let value = attached.or_else(|| args.value());
            if value.is_none() {
                missing = true;
                let (kind, name) = arg.strip_prefix(b"--").map_or(("switch", arg), |name| ("option", name));
                eprintln!("error: {kind} `{}' requires a value", String::from_utf8_lossy(name));
            }
            value
        };
        match arg {
            b"--repo" if !plumbing => {
                let Some(value) = value() else { return Ok(ExitStatus::Code(129)) };
                repo = Some(value);
            }
            b"--no-repo" if !plumbing => repo = None,
            b"--all" | b"--no-all" => opts.all = arg == b"--all",
            b"--branches" | b"--no-branches" if !plumbing => opts.all = arg == b"--branches",
            b"u" | b"--set-upstream" if !plumbing => opts.set_upstream = true,
            b"--no-set-upstream" if !plumbing => opts.set_upstream = false,
            b"--mirror" | b"--no-mirror" => {
                opts.mirror = arg == b"--mirror";
                // Porcelain toggles both bits in option order; send-pack toggles only selection.
                if !plumbing {
                    opts.force = opts.mirror;
                }
            }
            b"--no-receive-pack" | b"--no-exec" => {
                opts.receive = None;
                receiver_unset = plumbing;
            }
            b"--receive-pack" | b"--exec" => {
                let Some(value) = value() else { return Ok(ExitStatus::Code(129)) };
                opts.receive = Some(OsStr::from_bytes(value));
                receiver_unset = false;
            }
            b"--atomic" | b"--no-atomic" => opts.atomic = arg == b"--atomic",
            b"--signed" => {
                opts.signed = signing(attached).map_err(|_| {
                    Error::invalid(format!(
                        "bad signed argument: {}",
                        String::from_utf8_lossy(attached.unwrap_or_default())
                    ))
                })?;
            }
            b"--no-signed" => opts.signed = Signing::Off,
            b"--thin" => opts.thin = true,
            b"--no-thin" => opts.thin = false,
            b"--force" | b"f" => opts.force = true,
            b"--no-force" => opts.force = false,
            b"--force-with-lease" => {
                if !opts.leases.add(ctx, attached)? {
                    return Ok(ExitStatus::Code(129));
                }
            }
            b"--no-force-with-lease" => opts.leases = Leases::default(),
            b"--force-if-includes" => opts.includes = true,
            b"--no-force-if-includes" => opts.includes = false,
            b"--dry-run" | b"n" => opts.dry = true,
            b"--no-dry-run" => opts.dry = false,
            b"--tags" | b"--no-tags" if !plumbing => opts.tags = arg == b"--tags",
            b"--follow-tags" | b"--no-follow-tags" if !plumbing => opts.follow_tags = arg == b"--follow-tags",
            b"--prune" | b"--no-prune" if !plumbing => opts.prune = arg == b"--prune",
            b"--progress" | b"--no-progress" => opts.progress = Some(arg == b"--progress"),
            b"--delete" | b"d" | b"--no-delete" if !plumbing => opts.delete = arg != b"--no-delete",
            b"--porcelain" | b"--no-porcelain" if !plumbing => opts.porcelain = arg == b"--porcelain",
            b"--quiet" | b"q" => verbosity = verbosity.min(0) - 1,
            b"--verbose" | b"v" => verbosity = verbosity.max(0) + 1,
            b"--no-quiet" | b"--no-verbose" => verbosity = 0,
            b"--no-verify" | b"--verify" if !plumbing => opts.no_verify = arg == b"--no-verify",
            b"--no-recurse-submodules" if !plumbing => opts.recursion = Recursion::No,
            b"--recurse-submodules" if !plumbing => {
                let Some(mode) = value() else { return Ok(ExitStatus::Code(129)) };
                opts.recursion = if mode == b"only-is-on-demand" {
                    opts.recursion.for_child(true)
                } else {
                    push_recursion("recurse-submodules", Some(mode))?
                };
            }
            b"--no-push-option" => push_options.clear(),
            b"--push-option" | b"o" if !plumbing || arg == b"--push-option" => {
                let Some(value) = value() else { return Ok(ExitStatus::Code(129)) };
                push_options.push(value);
            }
            b"4" | b"--ipv4" if !plumbing => opts.family = Some(Family::V4),
            b"6" | b"--ipv6" if !plumbing => opts.family = Some(Family::V6),
            [flag] if flag.is_ascii_graphic() => {
                eprintln!("error: unknown switch `{}'", char::from(*flag));
                return crate::help::usage_error(if plumbing { b"send-pack" } else { b"push" });
            }
            _ if plumbing => {
                if !plumbing::option(&mut opts, arg, value) {
                    if missing {
                        return Ok(ExitStatus::Code(129));
                    }
                    return crate::help::usage_error(b"send-pack");
                }
            }
            _ => return crate::help::usage_error(b"push"),
        }
    }
    // send-pack takes a one-bit verbose field; porcelain uses signed transport verbosity.
    if plumbing {
        opts.verbosity = u8::from(verbosity & 1 != 0);
    } else {
        opts.quiet = verbosity < 0;
        opts.verbosity = u8::try_from(verbosity.clamp(0, 3)).unwrap_or_default();
    }
    // --signed applies to the parent, never to the separate child invocations.
    if opts.recursion == Recursion::Only {
        opts.signed = Signing::Off;
    }
    if !push_options.is_empty() {
        opts.push_options = push_options;
    }
    let mut rest = positional.into_iter();
    // A positional repository takes precedence over push --repo.
    let requested = rest.next().or(repo);
    let mut specs = rest.collect::<Vec<_>>();
    // Unlike push, send-pack has no configured fallback for a cleared program.
    if plumbing && (requested.is_none() || receiver_unset) {
        return crate::help::usage_error(b"send-pack");
    }
    if plumbing {
        for spec in &specs {
            validate::<H>(spec)?;
        }
    }
    if opts.stateless {
        return Err(Error::unsupported("stateless send-pack"));
    }
    let lines;
    if opts.stdin {
        lines = plumbing::read_specs::<H>(io::stdin().lock(), 64 << 20)?;
        specs.extend(lines.split_inclusive(|&b| b == b'\n').map(plumbing::spec_line));
    }
    if plumbing && (opts.mirror && opts.all || (opts.all || opts.mirror) && !specs.is_empty()) {
        return crate::help::usage_error(b"send-pack");
    }
    if plumbing && specs.is_empty() && !opts.all && !opts.mirror {
        specs.push(b":");
    }
    if !plumbing {
        if requested == Some(b"") {
            return Err(Error::invalid("bad repository ''"));
        }
        let selections = [
            (opts.delete, "'--delete'"),
            (opts.tags, "'--tags'"),
            (opts.all, "'--all/--branches'"),
            (opts.mirror, "'--mirror'"),
        ];
        let active: Vec<_> = selections.into_iter().filter_map(|(set, name)| set.then_some(name)).collect();
        if let [first, rest @ .., last] = active.as_slice() {
            let names = if rest.is_empty() {
                format!("{first} and {last}")
            } else {
                format!("{first}, {}, and {last}", rest.join(", "))
            };
            return Err(Error::invalid(format!("options {names} cannot be used together")));
        }
        if opts.delete && specs.is_empty() {
            return Err(Error::invalid("--delete doesn't make sense without any refs"));
        }
        if opts.all && !specs.is_empty() {
            return Err(Error::invalid("--all can't be combined with refspecs"));
        }
    }
    if opts.mirror && !specs.is_empty() {
        return Err(Error::invalid("--mirror can't be combined with refspecs"));
    }
    let mut receipts = Receipts::default();
    let mut checks = Vec::new();
    let status = push_targets::<H>(ctx, opts, requested, specs, &mut receipts, &mut Vec::new(), &mut checks);
    // A later local error must not discard the receiver's porcelain rows.
    ctx.out.write_all(&receipts.output).map_err(crate::output_error)?;
    status
}

// Expand porcelain shorthand before classifying patterns or starting a receiver.
fn selections<'a>(specs: &[&'a [u8]], delete: bool) -> Result<Vec<Cow<'a, [u8]>>> {
    let mut result = Vec::with_capacity(specs.len());
    let mut args = specs.iter().copied();
    while let Some(spec) = args.next() {
        result.push(if spec == b"tag" {
            let name = args.next().ok_or_else(|| Error::invalid("tag shorthand without <tag>"))?;
            let prefix = if delete { b":refs/tags/".as_slice() } else { b"refs/tags/" };
            Cow::Owned([prefix, name].concat())
        } else if delete {
            if spec.is_empty() || spec.contains(&b':') {
                return Err(Error::invalid("--delete only accepts plain target ref names"));
            }
            Cow::Owned([b":", spec].concat())
        } else {
            Cow::Borrowed(spec)
        });
    }
    Ok(result)
}

fn validate<H: HashKind>(spec: &[u8]) -> Result<()> {
    transfer::refspec::check_push_in(spec, Some(H::FORMAT)).map_err(|_| transfer::refspec::invalid(spec))
}

fn signing(value: Option<&[u8]>) -> Result<Signing> {
    if value.is_some_and(|v| v.eq_ignore_ascii_case(b"if-asked")) {
        return Ok(Signing::IfAsked);
    }
    Ok(if fori_repo::config_boolean(value)? { Signing::Required } else { Signing::Off })
}

#[test]
fn signing_policy_never_downgrades_a_certificate_request() -> Result<()> {
    assert_eq!(signing(None)?, Signing::Required);
    assert_eq!(signing(Some(b"1"))?, Signing::Required);
    assert_eq!(signing(Some(b"if-asked"))?, Signing::IfAsked);
    assert_eq!(signing(Some(b"false"))?, Signing::Off);
    assert!(signing(Some(b"sometimes")).is_err());
    Ok(())
}

// RUN_SETUP moves to the worktree root only when invoked inside it. Use
// the same base for discovery, negotiation and the receiving service.
pub(super) fn push_dir<'a>(ctx: &'a Context<'_>) -> &'a std::path::Path {
    transfer::setup_dir(&ctx.repo.layout, &ctx.cwd)
}

fn push_targets<'a, H: HashKind>(
    ctx: &'a Context<'_>,
    mut opts: Options<'_, H>,
    requested: Option<&'a [u8]>,
    specs: Vec<&[u8]>,
    out: &mut Receipts,
    groups: &mut Vec<&'a [u8]>,
    checks: &mut Vec<Check<H>>,
) -> Result<ExitStatus> {
    let mut targets = Vec::new();
    if !opts.plumbing
        && let Some(name) = requested
    {
        for (_, key, value) in ctx.repo.config.entries() {
            if key.strip_prefix(b"remotes.") == Some(name) {
                let list = value.ok_or_else(|| Error::invalid("remote group requires a value"))?;
                targets.extend(list.split(|b| matches!(b, b' ' | b'\t' | b'\n')).filter(|s| !s.is_empty()));
            }
        }
    }
    if targets.is_empty()
        && !opts.plumbing
        && let Some(name) = requested
        && let Some(slash) = name.iter().position(|&b| b == b'/')
        && let Some(branch) = name.get(slash + 1..).filter(|s| !s.is_empty())
        && let Some(prefix) = name.get(..slash)
        && !prefix.is_empty()
        && {
            let names = config::names(&ctx.repo.config);
            names.contains(prefix) && !names.contains(name)
        }
        && !push_dir(ctx).join(OsStr::from_bytes(name)).exists()
        && send::advice(ctx, "advice.pushrepolookslikeref")?
    {
        let mut text = format!(
            "hint: Did you mean to use: git push {} {}?",
            String::from_utf8_lossy(prefix),
            String::from_utf8_lossy(branch)
        );
        if ctx.repo.config.raw("advice.pushrepolookslikeref").is_none() {
            text.push_str(
                "\nhint: Disable this message with \"git config set --global advice.pushRepoLooksLikeRef false\"",
            );
        }
        return Err(Error::invalid(format!(
            "'{}' is not a valid push target\n{}",
            String::from_utf8_lossy(name),
            send::hints(&crate::colour::Palette::advice(&ctx.repo.config, false)?, &text)
        )));
    }
    if targets.len() <= 1 {
        if !groups.is_empty() && !opts.preview {
            fori_repo::Hooks::begin_push_member(&ctx.repo);
        }
        return push::<H>(ctx, opts, targets.first().copied().or(requested), specs, out, None, checks);
    }
    if opts.atomic {
        return Err(Error::invalid("--atomic can only be used when pushing to one remote"));
    }
    let group = requested.ok_or_else(|| Error::invalid("missing group name"))?;
    if groups.len() >= 32 || groups.contains(&group) {
        return Err(Error::unsupported("cyclic or excessively nested push group"));
    }
    // Git starts a fresh push per member, forwarding positive protections
    // but not their negations. Resolve them once, before any member preview.
    if groups.is_empty() {
        opts.force |= opts.mirror;
        opts.includes |= ctx.repo.config.boolean("push.useforceifincludes", false)?;
        if opts.recursion != Recursion::Only
            && opts.signed == Signing::Off
            && let Some(value) = ctx.repo.config.raw("push.gpgsign")
        {
            opts.signed = signing(value)?;
            opts.group_signing_conflict = !opts.dry && opts.signed != Signing::Off;
        }
    }
    groups.push(group);
    let status = push_many(opts, targets.iter().copied(), out, checks, true, |name, opts, out, nested| {
        push_targets::<H>(ctx, opts, Some(name), specs.clone(), out, groups, &mut nested.targets)
    });
    groups.pop();
    status
}

// Keep nested previews: re-running them after an earlier push could retry a
// failed receiver or authorize a different URL from a changed legacy file.
struct Check<H: HashKind> {
    name: Vec<u8>,
    status: Result<ExitStatus>,
    nested: Preflight<H>,
}

impl<H: HashKind> Check<H> {
    // Deferring a refusal for the hook must not extend the authorized URL list.
    fn stops_urls(&self) -> bool {
        self.status.is_err() || self.nested.url.as_ref().is_some_and(|saved| saved.atomic_error.is_some())
    }
}

struct Preflight<H: HashKind> {
    targets: Vec<Check<H>>,
    // Keep each URL's selection and deferred refusal with its own result.
    url: Option<Box<children::Preview<H>>>,
}

fn push_many<'a, 'b, H: HashKind>(
    opts: Options<'a, H>,
    targets: impl Iterator<Item = &'b [u8]> + Clone,
    out: &mut Receipts,
    checks: &mut Vec<Check<H>>,
    group: bool,
    mut send: impl FnMut(&'b [u8], Options<'a, H>, &mut Receipts, &mut Preflight<H>) -> Result<ExitStatus>,
) -> Result<ExitStatus> {
    if opts.preview || !opts.multiple {
        let save_url = !group
            && opts.depth == 0
            && (opts.recursion != Recursion::No || opts.atomic || opts.leases.uses_tracking());
        for name in targets.clone() {
            let mut nested = Preflight { targets: Vec::new(), url: save_url.then(Box::default) };
            let status = send(name, Options { preview: true, multiple: true, ..opts.clone() }, out, &mut nested);
            if let Err(e) = &status
                && matches!(e.reason(), fori_core::Reason::Unsupported(_))
            {
                return status;
            }
            if opts.preview && opts.depth != 0 && !matches!(status, Ok(ExitStatus::Success)) {
                return status;
            }
            let check = Check { name: name.to_vec(), status, nested };
            let stop = !group && check.stops_urls();
            checks.push(check);
            if stop {
                break;
            }
        }
    }
    if opts.preview {
        return Ok(ExitStatus::Success);
    }
    // Check the entire reachable list before its first publication. A fatal
    // URL truncates that list; its successors must never be contacted.
    if opts.multiple {
        let truncated = !group && checks.last().is_some_and(Check::stops_urls);
        let limit = if truncated { checks.len() } else { usize::MAX };
        if targets.clone().take(limit).ne(checks.iter().map(|check| check.name.as_slice())) {
            return Err(Error::invalid("push destination changed after preflight"));
        }
    }
    let mut result = ExitStatus::Success;
    let mut targets = targets;
    for (Check { status, mut nested, .. }, target) in checks.drain(..).zip(&mut targets) {
        if group && !opts.quiet {
            out.output.extend_from_slice(b"Pushing to ");
            out.output.extend_from_slice(&transfer::anonymize(target));
            out.output.push(b'\n');
        }
        let status = match status {
            Ok(ExitStatus::Success) => send(target, Options { multiple: true, ..opts.clone() }, out, &mut nested),
            other => other,
        };
        // Git's do_push runs URLs in one process. Only push_multiple
        // isolates a fatal error so the next group member can run.
        match status {
            Ok(ExitStatus::Success) => continue,
            Ok(ExitStatus::Fatal) | Err(_) if !group => return status,
            Err(e) => eprintln!("fatal: {e}"),
            Ok(_) => (),
        }
        if group {
            eprintln!("error: could not push to {}", String::from_utf8_lossy(&transfer::anonymize(target)));
        }
        result = ExitStatus::Failure;
    }
    if targets.next().is_some() {
        // A veto can mask the fatal error, but cannot authorize the unchecked suffix.
        eprintln!("error: skipping remaining push URLs after failed preflight");
        return Ok(ExitStatus::Failure);
    }
    Ok(result)
}

#[test]
fn fatal_receiver_exit_stops_urls_but_not_independent_remotes() -> Result<()> {
    for group in [false, true] {
        let mut sent = Vec::new();
        let status = push_many(
            Options::<Sha1>::default(),
            [b"one".as_slice(), b"two"].into_iter(),
            &mut Receipts::default(),
            &mut Vec::new(),
            group,
            |target, opts, _, _| {
                if !opts.preview {
                    sent.push(target);
                    if target == b"one" {
                        return Ok(ExitStatus::Fatal);
                    }
                }
                Ok(ExitStatus::Success)
            },
        )?;
        if group {
            assert_eq!(status, ExitStatus::Failure);
            assert_eq!(sent, [b"one", b"two"]);
        } else {
            assert_eq!(status, ExitStatus::Fatal);
            assert_eq!(sent, [b"one"]);
        }
    }
    Ok(())
}

#[test]
fn atomic_refusal_bounds_both_passes_even_when_a_hook_vetoes() -> Result<()> {
    let mut visits = Vec::new();
    let status = push_many(
        Options::<Sha1> { atomic: true, ..Options::default() },
        [b"first".as_slice(), b"denied", b"unchecked"].into_iter(),
        &mut Receipts::default(),
        &mut Vec::new(),
        false,
        |target, opts, _, nested| {
            visits.push((target, opts.preview));
            if target == b"denied" {
                let Some(saved) = &mut nested.url else { return Err(Error::invalid("missing preview")) };
                if !opts.preview {
                    assert!(saved.atomic_error.is_some());
                    return Ok(ExitStatus::Failure);
                }
                saved.atomic_error = Some(Error::invalid("atomic refused"));
            }
            Ok(ExitStatus::Success)
        },
    )?;
    assert_eq!(status, ExitStatus::Failure);
    assert_eq!(visits, [(b"first".as_slice(), true), (b"denied", true), (b"first", false), (b"denied", false)]);
    Ok(())
}

#[test]
fn changed_url_list_stops_before_the_first_send() -> Result<()> {
    let mut receipts = Receipts::default();
    let mut checks = Vec::new();
    let opts = Options::<Sha1> { multiple: true, ..Options::default() };
    let first = b"first".as_slice();
    push_many(
        Options { preview: true, ..opts.clone() },
        [first].into_iter(),
        &mut receipts,
        &mut checks,
        false,
        |_, _, _, _| Ok(ExitStatus::Success),
    )?;
    let mut sent = false;
    let result = push_many(opts, [first, b"added"].into_iter(), &mut receipts, &mut checks, false, |_, _, _, _| {
        sent = true;
        Ok(ExitStatus::Success)
    });
    assert!(result.is_err());
    assert!(!sent);
    Ok(())
}

struct Row<'a, H: HashKind> {
    source: &'a [u8],
    peerless: bool,
    change: Update<'a, H>,
    decision: Decision,
    refusal: Option<Refusal>,
}

enum Refusal {
    Missing,
    Rejected(Vec<u8>),
}
impl Refusal {
    fn message(&self) -> &[u8] {
        match self {
            Self::Missing => b"remote failed to report status",
            Self::Rejected(reason) => reason,
        }
    }
}

fn tracking_name<'a>(specs: &[Spec<'_>], name: &[u8], scratch: &'a mut Vec<u8>) -> Result<Option<RefName<'a>>> {
    if !specs.iter().any(|s| s.mode == Mode::Exclude && s.matches(name))
        && let Some(spec) = specs.iter().find(|s| s.destination.is_some() && s.matches(name))
    {
        spec.expand(name, scratch)?;
        return RefName::qualified(scratch).map(Some);
    }
    Ok(None)
}

#[cfg(test)]
#[path = "../tests/transfer/leases.rs"]
mod lease_tests;

struct Expectation<H: HashKind> {
    old: Id<H>,
    // Only a matching, unforced tracking lease relies on local evidence.
    tracking: Option<Vec<u8>>,
}

// Re-read the selected names, not the entire remote namespace or one packed
// image per lease. An unresolved symbolic ref is not evidence of absence.
fn stale_leases<'a, H: HashKind>(
    refs: &dyn RefStore<H>,
    leases: impl Iterator<Item = &'a Expectation<H>>,
    publishing: bool,
) -> Result<HashSet<&'a [u8]>> {
    let mut missing = Vec::new();
    let mut tips = Vec::new();
    let mut expected = HashMap::new();
    for lease in leases {
        let Some(local) = lease.tracking.as_deref() else { continue };
        let name = RefName::qualified(local)?;
        if expected.insert(name, lease.old).is_some() {
            continue;
        }
        // Discovery (and dry run) uses resolved tips. Publication, like
        // publish_tracking_with, requires raw absence or a direct ref.
        if publishing && lease.old.is_null() {
            missing.push(name);
        } else {
            tips.push(name);
        }
    }
    let mut stale = HashSet::new();
    if !missing.is_empty() {
        let present = refs.present(&missing)?;
        if present.len() != missing.len() {
            return Err(Error::invalid("incomplete tracking lease lookup"));
        }
        for (name, exists) in missing.into_iter().zip(present) {
            if exists {
                stale.insert(name.as_bytes());
            }
        }
    }
    if !tips.is_empty() {
        let mut page = RefPage::default();
        if refs.read_batch(Query::Candidates(&tips), &mut page)? != Next::Done || page.broken().next().is_some() {
            return Err(Error::invalid("incomplete tracking lease lookup"));
        }
        let mut rows = page.rows().peekable();
        for name in tips {
            let row = rows.next_if(|row| row.name == name.as_bytes());
            let current = row.as_ref().map_or_else(Id::null, |row| row.id);
            if expected.get(&name) != Some(&current) || publishing && row.is_some_and(|r| r.symbolic.is_some()) {
                stale.insert(name.as_bytes());
            }
        }
        if rows.next().is_some() {
            return Err(Error::invalid("unexpected tracking lease result"));
        }
    }
    Ok(stale)
}

// Git transport.c:print_ok_ref_status and transport_update_tracking_ref.
// One submitted ref may have several successful destinations. Expand only
// after the entire response and child exit have been checked.
fn rewritten<'a, H: HashKind>(
    rows: Vec<Row<'a, H>>,
    reports: &'a HashMap<usize, Vec<Rewrite<H>>>,
) -> Result<Vec<Row<'a, H>>> {
    if reports.is_empty() {
        return Ok(rows);
    }
    let mut expanded = Vec::with_capacity(rows.len());
    let mut sent = 0;
    for row in rows {
        if !row.decision.send() {
            expanded.push(row);
            continue;
        }
        let reports = reports.get(&sent);
        sent += 1;
        let Some(reports) = reports else {
            expanded.push(row);
            continue;
        };
        for report in reports {
            let name = report.name.as_deref().unwrap_or(row.change.name);
            RefName::qualified(name)?;
            let old = report.old.unwrap_or(row.change.old);
            let new = report.new.unwrap_or(row.change.new);
            let decision = if row.change.new.is_null() {
                Decision::Delete
            } else if old.is_null() {
                Decision::Create
            } else if report.forced || row.decision == Decision::Force {
                Decision::Force
            } else {
                Decision::Advance
            };
            expanded.push(Row { change: Update { old, new, name }, decision, refusal: None, ..row });
        }
    }
    Ok(expanded)
}

fn push<'a, H: HashKind>(
    ctx: &'a Context<'_>,
    mut opts: Options<'a, H>,
    requested: Option<&'a [u8]>,
    specs: Vec<&'a [u8]>,
    out: &mut Receipts,
    mut child: Option<&mut children::Preview<H>>,
    checks: &mut Vec<Check<H>>,
) -> Result<ExitStatus> {
    let layout = &ctx.repo.layout;
    let config = &ctx.repo.config;
    if !opts.preview && (!opts.plumbing || opts.tracking_remote.is_some()) {
        config::check_services(config, Some(layout))?;
    }
    let head = revision::head::<H>(layout)?;
    if opts.plumbing {
        if !opts.helper_status {
            opts.transport = send::transport_colour(ctx).map_err(|error| error.fatal(ctx))?;
        }
        let dest = requested.ok_or_else(|| Error::invalid("missing destination"))?;
        let remote = plumbing::destination(config, layout, dest, opts.tracking_remote)?;
        return push_url(ctx, opts, (&remote, dest), &head, specs, out, child);
    }
    // Git reads every branch's remote settings, not just the selected source.
    for (_, key, value) in config.entries() {
        if key.starts_with(b"branch..") {
            return Err(Error::invalid(format!("bad config variable '{}'", String::from_utf8_lossy(key))));
        }
        if value.is_none()
            && (key == b"remote.pushdefault"
                || key.strip_prefix(b"branch.").is_some_and(|field| {
                    field.ends_with(b".remote") || field.ends_with(b".pushremote") || field.ends_with(b".merge")
                }))
        {
            return Err(Error::invalid(format!("missing value for '{}'", String::from_utf8_lossy(key))));
        }
    }
    let branch = head.name.strip_prefix(b"refs/heads/");
    let override_name = branch
        .and_then(|name| config.branch_values(name, b".pushremote").next_back().flatten())
        .or_else(|| config.get("remote.pushdefault"));
    let remote = config::remote_for_head(config, Some((layout, &head.name)), requested.or(override_name))?
        .ok_or_else(upstream::missing_destination)?;
    if opts.receive.is_none() {
        opts.receive = remote.service(config, b".receivepack")?;
    }
    let urls = remote.push_urls(config)?;
    let first = urls.first().ok_or_else(|| Error::invalid("no push URL"))?;
    opts.transport = match send::transport_colour(ctx) {
        Ok(palette) => palette,
        // Defer this immutable refusal to the real group member, not a child preview.
        Err(_) if opts.preview && opts.depth == 0 => return Ok(ExitStatus::Success),
        Err(error) => {
            if opts.verbosity > 0 && !opts.preview {
                diagnostic(&[b"Pushing to ", &transfer::anonymize(first), b"\n"])?;
            }
            let send::ColourError::Invalid(raw) = error else { return Err(error.fatal(ctx)) };
            diagnostic(&[b"error: invalid color value: ", raw, b"\n"])?;
            failed_push(&opts, first)?;
            return Ok(ExitStatus::Failure);
        }
    };
    if let [url] = urls.as_slice()
        && !opts.multiple
    {
        return push_url(ctx, opts, (&remote, url), &head, specs, out, child);
    }
    if urls.len() != 1
        && let Some(saved) = child.as_deref_mut()
    {
        saved.sole_child = false;
    }
    // Keep the named remote's refspecs and tracking rules for every URL.
    push_many(opts, urls.iter().map(Vec::as_slice), out, checks, false, |url, opts, out, nested| {
        let preview = child.as_deref_mut().or(nested.url.as_deref_mut());
        push_url(ctx, opts, (&remote, url), &head, specs.clone(), out, preview)
    })
}

fn push_url<H: HashKind>(
    ctx: &Context<'_>,
    mut opts: Options<'_, H>,
    (remote, url): (&config::Remote<'_>, &[u8]),
    selected: &fori_refs::Resolved<H>,
    mut specs: Vec<&[u8]>,
    receipts: &mut Receipts,
    mut preview: Option<&mut children::Preview<H>>,
) -> Result<ExitStatus> {
    let layout = &ctx.repo.layout;
    let config = &ctx.repo.config;
    let partial = crate::fsck::has_promisor(ctx)?;
    if partial && opts.preview && opts.depth == 0 {
        return Err(Error::unsupported("partial push in a group"));
    }
    let shallow_path = layout.common_dir.join("shallow");
    let shallow = transfer::shallow::read::<H>(&shallow_path)?;
    let store = ctx.objects::<H>()?;
    let refs = refs::store::<H>(ctx)?;
    let head = selected.name.as_slice();
    let branch = head.strip_prefix(b"refs/heads/");
    if !opts.plumbing
        && let Some(value) = remote.field(config, b".mirror")?.last()
        && fori_repo::config_boolean(Some(value))?
    {
        if !specs.is_empty() {
            return Err(Error::invalid("--mirror can't be combined with refspecs"));
        }
        if opts.all || opts.tags || opts.delete {
            return Err(Error::unsupported("mirror push with other selections"));
        }
        opts.mirror = true;
        opts.force = true;
    }
    let receive = opts.receive;
    if receive.is_some_and(|program| program.as_bytes().trim_ascii().is_empty()) {
        return Err(Error::invalid("empty receive-pack program"));
    }
    if receive.is_some() && opts.preview {
        use fori_net::endpoint::Endpoint;
        // A receiver can mutate state even during discovery. Only preview
        // direct local pushes whose checks don't need its advertisement.
        if opts.depth != 0
            || opts.group_signing_conflict
            || opts.recursion != Recursion::No
            || config::vcs_url(config, remote.name, url)?.is_some()
            || !matches!(Endpoint::parse_user(url)?, Endpoint::Local(_) | Endpoint::File(_))
        {
            return Err(Error::unsupported("custom receiver during push preflight"));
        }
        transfer::check_url(config, url)?;
        transfer::version(config)?;
    }
    let push_options = opts.push_options.as_slice();
    if push_options.iter().any(|v| v.contains(&b'\n')) {
        return Err(Error::invalid("push options must not have new line characters"));
    }
    if opts.all {
        specs.push(b"refs/heads/*:refs/heads/*");
    }
    let configured = if opts.plumbing { Vec::new() } else { remote.field(config, b".push")? };
    let explicit = !specs.is_empty() && !opts.plumbing;
    let specs = if specs.is_empty() && !opts.tags { configured.clone() } else { specs };
    let mapped_mirror = opts.mirror && !specs.is_empty();
    let follow_tags = opts.follow_tags && (!opts.mirror || mapped_mirror);
    let mut auto_setup = false;
    let track = !opts.plumbing || opts.tracking_remote.is_some();
    let mapping = |raw| Spec::fetch_in(raw, Some(H::FORMAT));
    let fetch = if track {
        remote.field(config, b".fetch")?.into_iter().map(mapping).collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let alias_specs = if fetch.is_empty() && !opts.dry && !opts.plumbing {
        remote.alias_fetch(config)?.into_iter().map(mapping).collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let negotiate = config.boolean("push.negotiate", false)?;
    // send-pack can disable the packer's bitmap policy, not force it on.
    let push_bitmaps = config.boolean("push.usebitmaps", true)?;
    let pack_bitmaps = config.boolean("pack.usebitmaps", true)?;
    let walk = if config.boolean("pack.usepathwalk", false)? {
        send::Walk::ByPath
    } else if push_bitmaps && pack_bitmaps && !partial {
        send::Walk::Bitmap { use_midx: config.boolean("core.multipackindex", true)? }
    } else {
        send::Walk::Plain
    };
    let includes = opts.includes;
    let leases = &opts.leases;
    let diagnostics = transfer::diagnostics::style(config);
    let advice = crate::colour::Palette::advice(&ctx.repo.config, false)?;
    let mut patterns = send::Patterns::default();
    if opts.tags {
        patterns.parse::<H>(b"refs/tags/*")?;
    }
    let expanded = if explicit { selections(&specs, opts.delete)? } else { Vec::new() };
    let mut singles = Vec::new();
    if explicit {
        for (index, spec) in expanded.iter().enumerate() {
            if !patterns.parse::<H>(spec)? {
                validate::<H>(spec)?;
                // Only ordinary source operands participate in configured remapping.
                let remap = matches!(spec, Cow::Borrowed(_)) && !spec.contains(&b':') && !spec.starts_with(b"+");
                singles.push((spec.as_ref(), remap.then_some(index)));
            }
        }
    } else {
        for &spec in &specs {
            if !patterns.parse::<H>(spec)? {
                singles.push((spec, None));
            }
        }
    }
    if mapped_mirror {
        patterns.mirror_matching()?;
    } else if opts.prune {
        patterns.check_prune()?;
    }
    let mut plan = Plan::default();
    let upstream;
    let default_spec = if !opts.mirror && specs.is_empty() && !opts.tags {
        let default = config.get("push.default").unwrap_or(b"simple");
        // -u records a successful push; only autoSetupRemote can supply a missing upstream.
        auto_setup = opts.auto
            && !remote.has_merge
            && branch.is_some()
            && matches!(default, b"current" | b"simple" | b"upstream" | b"tracking");
        let other = branch.is_some_and(|name| !upstream::same_remote(config, name, remote.name));
        let display = transfer::anonymize(remote.name);
        let spec = match default {
            b"upstream" | b"tracking" if other => {
                return Err(Error::invalid(format!(
                    "You are pushing to remote '{}', which is not the upstream of\nyour current branch '{}', without telling me what to push\nto update which remote branch.",
                    String::from_utf8_lossy(&display),
                    String::from_utf8_lossy(branch.unwrap_or_default())
                )));
            }
            b"upstream" | b"tracking" if auto_setup => head,
            b"matching" => b":".as_slice(),
            b"current" if branch.is_some() => head,
            b"simple" if branch.is_some() && (auto_setup || remote.merge.as_slice() == [head] || other) => head,
            b"upstream" | b"tracking" if branch.is_some() && remote.merge.len() == 1 => {
                let target = remote.merge.first().ok_or_else(|| Error::invalid("missing upstream"))?;
                upstream = [head, b":", *target].concat();
                &upstream
            }
            b"nothing" => {
                return Err(Error::invalid(
                    "You didn't specify any refspecs to push, and push.default is \"nothing\".",
                ));
            }
            b"simple" | b"upstream" | b"tracking"
                if let Some(branch) = branch
                    && !remote.has_merge =>
            {
                let branch = String::from_utf8_lossy(branch);
                return Err(Error::invalid(format!(
                    "The current branch {branch} has no upstream branch.\nTo push the current branch and set the remote as upstream, use\n\n    git push --set-upstream {} {branch}\n\nTo have this happen automatically for branches without a tracking\nupstream, see 'push.autoSetupRemote' in 'git help config'.\n",
                    String::from_utf8_lossy(&display)
                )));
            }
            b"simple" | b"upstream" | b"tracking" | b"current" if branch.is_none() => {
                return Err(Error::invalid(format!(
                    "You are not currently on a branch.\nTo push the history leading to the current (detached HEAD)\nstate now, use\n\n    git push {} HEAD:<name-of-remote-branch>\n",
                    String::from_utf8_lossy(&display)
                )));
            }
            b"simple" | b"upstream" | b"tracking" if remote.merge.len() > 1 => {
                return Err(Error::invalid(format!(
                    "The current branch {} has multiple upstream branches, refusing to push.",
                    String::from_utf8_lossy(branch.unwrap_or_default())
                )));
            }
            b"simple" if let [target] = remote.merge.as_slice() => {
                let target = String::from_utf8_lossy(target.strip_prefix(b"refs/heads/").unwrap_or(target));
                let name = String::from_utf8_lossy(&display);
                let mut message = format!(
                    "The upstream branch of your current branch does not match\nthe name of your current branch.  To push to the upstream branch\non the remote, use\n\n    git push {name} HEAD:{target}\n\nTo push to the branch of the same name on the remote, use\n\n    git push {name} HEAD\n"
                );
                if config.get("push.default").is_none() {
                    message.push_str("\nTo choose either option permanently, see push.default in 'git help config'.\n");
                }
                if config.get("branch.autosetupmerge") != Some(b"simple") {
                    message.push_str("\nTo avoid automatically configuring an upstream branch when its name\nwon't match the local branch, see option 'simple' of branch.autoSetupMerge\nin 'git help config'.\n");
                }
                return Err(Error::invalid(message));
            }
            _ => return Err(Error::unsupported("push default or missing upstream")),
        };
        validate::<H>(spec)?;
        Some(spec)
    } else {
        None
    };
    if opts.verbosity > 0 && !opts.preview && !opts.plumbing {
        diagnostic(&[b"Pushing to ", &transfer::anonymize(url), b"\n"])?;
    }
    if let Some(spec) = default_spec
        && !patterns.parse::<H>(spec)?
    {
        singles.push((spec, None));
    }
    let operands = if singles.iter().any(|(_, index)| index.is_some()) {
        send::Operands::parse::<H>(&configured)?
    } else {
        send::Operands::default()
    };
    // Porcelain selects local sources before discovery. A receiver must not
    // replace a selected tip while advertising the destination refs.
    let mut sources = Vec::with_capacity(if opts.plumbing { 0 } else { singles.len() });
    let mut select = |plan: &mut Plan<H>, advertised: Option<&HashMap<&[u8], Id<H>>>| {
        for &(spec, remap) in &singles {
            if let Some(source) = plan.source(ctx, &*refs, spec)? {
                // A propagated refspec may not delete a child ref or resolve a revision there.
                if opts.depth != 0 && explicit && !source.named {
                    return Err(Error::invalid("submodule push source must name a ref"));
                }
                if let Some(remote) = advertised {
                    // send-pack checks each source and destination together, in operand order.
                    plan.expand(ctx, &*refs, remote, source, None)?;
                } else {
                    sources.push((source, remap));
                }
            }
        }
        plan.select(&*refs, &patterns, opts.mirror && !mapped_mirror, follow_tags)
    };
    if !opts.plumbing {
        select(&mut plan, None)?;
        if !plan.errors.is_empty() {
            for message in &plan.errors {
                eprintln!("error: {message}");
            }
            failed_push(&opts, url)?;
            return Ok(ExitStatus::Failure);
        }
    }
    let setup = opts.set_upstream || auto_setup;
    if setup {
        upstream::check_destination(config, remote.name)?;
    }
    let tracking = if fetch.is_empty() { &alias_specs } else { &fetch };
    if !opts.dry && !tracking.is_empty() {
        fori_repo::Hooks::check_tracking_jobs(&ctx.repo)?;
    }
    let graph = || {
        if shallow.is_empty() {
            return ranges::history(ctx, &store);
        }
        let mut overrides = ranges::replacements(ctx)?;
        ranges::read_grafts(ctx, &mut overrides)?;
        for &id in &shallow {
            overrides.shallow(id);
        }
        Ok(fori_history::History::new(&store, overrides))
    };
    // A receiver can add a reflog entry while advertising the same tracked
    // commit. Only evidence already present before contact can grant a lease.
    let integration = |observed: &HashMap<Vec<u8>, Id<H>>| -> Result<HashSet<Vec<u8>>> {
        let mut accepted = HashSet::new();
        if includes && !opts.force && !observed.is_empty() && leases.uses_tracking() {
            let mut history = graph()?;
            let mut scratch = Vec::new();
            for name in leases.integration_candidates(&*refs)? {
                if !patterns.excluded(&name)
                    && let Some(local) = tracking_name(&fetch, &name, &mut scratch)?
                    && let Some(&old) = observed.get(local.as_bytes())
                    && send::includes(&*refs, &store, Some(&mut history), &name, local, old, false)?
                {
                    accepted.insert(name);
                }
            }
        }
        Ok(accepted)
    };
    let pin_leases = opts.depth == 0 && opts.recursion == Recursion::No && preview.is_some() && leases.uses_tracking();
    if opts.preview && receive.is_some() {
        // A custom receiver cannot run in preview. Pin the local evidence
        // before any earlier URL's hook or receiver can grant a new lease.
        if pin_leases && let Some(saved) = preview.as_deref_mut() {
            let tracking = transfer::updates::tracking(&*refs, &[], &fetch)?;
            let integrated = integration(&tracking)?;
            saved.custom = Some(plan.local_selection(&sources, tracking, integrated)?);
        }
        return Ok(ExitStatus::Success);
    }
    let observed = if tracking.is_empty() || opts.dry && !leases.uses_tracking() {
        HashMap::new()
    } else {
        transfer::updates::tracking(&*refs, &[], tracking)?
    };
    let initial = integration(&observed)?;
    let controls = transfer::Controls {
        verbose: opts.verbosity,
        quiet: opts.quiet,
        progress: opts.progress,
        atomic: opts.atomic,
        depth: None,
    };
    let alias = (!opts.plumbing).then_some(remote.name);
    let peer = transfer::open_push(
        config,
        push_dir(ctx),
        (alias, url),
        receive,
        (opts.family, opts.thin),
        controls,
        &layout.objects_dir,
    )?;
    let mut bases = Vec::new();
    use transfer::source::Download;
    let (listing, session) = Listing::<H>::read_with_haves(peer, Some(&mut bases))?;
    let checked = |session: Download<H>, authorization: Result<()>| {
        if let Err(error) = authorization.and_then(|()| verify_boundary(&shallow_path, &shallow)) {
            session.finish().map_err(transfer::transport_error)?;
            return Err(error);
        }
        Ok(session)
    };
    let nonce = if opts.signed != Signing::Off {
        let Download::Wire(wire) = &session else {
            return Err(Error::unsupported("signed push via transport helper"));
        };
        wire.push_nonce().map(certificate::nonce).transpose()?.map(<[u8]>::to_vec)
    } else {
        None
    };
    if matches!(&session, Download::Helper(_)) && !shallow.is_empty() {
        return Err(Error::unsupported("shallow helper push"));
    }
    let helper_options = !opts.plumbing
        && !opts.dry
        && !opts.preview
        && opts.depth == 0
        && opts.recursion == Recursion::No
        && opts.signed == Signing::Off
        && shallow.is_empty();
    let export_options = helper_options && matches!(&session, Download::Wire(wire) if wire.supports_export_options());
    let capability_error = if nonce.is_none() && opts.signed == Signing::Required {
        Some("the receiving end does not support --signed push")
    } else if !push_options.is_empty()
        && !matches!(&session, Download::Wire(wire) if wire.supports_push_options())
        && !export_options
        && !matches!(&session, Download::Helper(batch) if helper_options && batch.supports_push_options())
    {
        Some("the receiving end does not support push options")
    } else {
        None
    };
    let direct = || -> Result<bool> {
        use fori_net::endpoint::Endpoint;
        Ok(opts.plumbing
            || config::vcs_url(config, remote.name, url)?.is_none()
                && matches!(
                    Endpoint::parse_user(url)?,
                    Endpoint::Local(_) | Endpoint::File(_) | Endpoint::Ssh { .. } | Endpoint::Git(_)
                ))
    };
    // A later advertisement cannot turn a failed preview into permission to send.
    let capability_error = preview.as_deref().and_then(|p| p.capability_error).or(capability_error);
    if let Some(message) = capability_error
        && (opts.depth != 0 || matches!(&session, Download::Helper(_)))
    {
        if opts.recursion == Recursion::No
            && let Some(saved) = preview.as_deref_mut().filter(|p| p.sole_child)
            && matches!(&session, Download::Wire(_))
            && direct()?
        {
            saved.capability_error = Some(message);
        } else {
            session.finish().map_err(transfer::transport_error)?;
            return Err(Error::invalid(message));
        }
    }
    let advertised: HashMap<_, _> = listing.advertised().collect();
    if opts.plumbing {
        // send-pack reads local refs only after receiving the advertisement.
        select(&mut plan, Some(&advertised))?;
    }
    // Git passes the effective refspecs, not the parent's selection flags.
    // In particular, --all and an unmapped mirror give children matching ':';
    // forwarding the synthetic heads wildcard would publish child-only branches.
    let mut child_specs = (opts.recursion != Recursion::No).then(|| {
        if opts.all || (opts.mirror && !mapped_mirror) {
            return vec![b":".to_vec()];
        }
        if let Some(spec) = default_spec {
            return vec![if spec == head { [head, b":", head].concat() } else { spec.to_vec() }];
        }
        // Shorthand can consume two arguments. Keep the expanded positions,
        // including patterns and exclusions interleaved with single operands.
        let mut child: Vec<_> = if explicit {
            expanded.iter().map(|spec| spec.to_vec()).collect()
        } else {
            specs.iter().map(|spec| spec.to_vec()).collect()
        };
        if opts.tags {
            child.push(b"refs/tags/*".to_vec());
        }
        child
    });
    for (source, remap) in sources {
        let mapped = if let Some(index) = remap {
            let child = child_specs.as_mut().map(|specs| &mut specs[index]);
            operands.remap(&source, ctx, child)?
        } else {
            None
        };
        plan.expand(ctx, &*refs, &advertised, source, mapped)?;
    }
    if !opts.mirror || mapped_mirror {
        plan.patterns(&*refs, &advertised, &patterns, opts.prune && !opts.mirror)?;
    }
    if opts.mirror {
        plan.mirror(&*refs, &advertised, mapped_mirror.then_some(&patterns), opts.prune)?;
    }
    // A receiver can block on advertisement while another writer advances HEAD.
    if let Some(tip) = selected.id {
        for index in 0..plan.rows.len() {
            let source = plan.name(&plan.rows[index].source)?;
            if source == head || source == b"HEAD" {
                plan.rows[index].id = tip;
            }
        }
    }
    // Selection, lease checks and the outgoing pack must agree on where
    // history ends, even when discovery blocked behind another writer.
    let mut session = checked(session, Ok(()))?;
    let tag_history = if follow_tags {
        let mut history = graph()?;
        plan.follow_tags(&store, &mut history, &advertised)?;
        Some(history)
    } else {
        None
    };
    let prior = preview.as_deref().filter(|_| pin_leases && !opts.preview);
    let custom = prior.and_then(|saved| saved.custom.as_ref());
    let changed_sources = match custom {
        Some(selection) => selection.changed(&plan, &patterns)?,
        None => HashSet::new(),
    };
    // Git filters the entire destination list, including unmatched advertisements.
    plan.exclude(&patterns);
    let destinations = || listing.advertised().filter(|(name, _)| !patterns.excluded(name));
    let mut order = HashMap::with_capacity(plan.rows.len());
    for candidate in &plan.rows {
        let name = plan.name(&candidate.dest)?;
        order.insert(name, usize::MAX);
    }
    let receiver_code = |exit: io::Result<()>| -> Result<u8> {
        let Err(error) = exit else { return Ok(0) };
        let Some(status) = fori_net::process::remote_status(&error) else {
            return Err(transfer::transport_error(error));
        };
        if opts.plumbing {
            // A service command or proxy argument can contain credentials.
            fori_core::child::report_signal(OsStr::new("receive-pack"), status);
        }
        Ok(u8::try_from(fori_core::child::exit_code(status)).unwrap_or(128))
    };
    // Git dies before sending a flush. Keep the fatal result even when the
    // receiver reports the EOF as a nonzero exit, but surface real wait errors.
    let abort = |session: Download<H>, error: Error, submodule: Option<&[u8]>| {
        if direct()?
            && let Download::Wire(wire) = session
        {
            let mut message = format!("fatal: {error}\n").into_bytes();
            if let Some(path) = submodule {
                message.extend_from_slice(b"fatal: process for submodule '");
                message.extend(path.iter().map(|&b| if b.is_ascii_control() { b'?' } else { b }));
                message.extend_from_slice(b"' failed\n");
            }
            let diagnostic = io::stderr().lock().write_all(&message);
            receiver_code(wire.abort_push())?;
            diagnostic.map_err(|e| Error::io("write", "stderr", e))?;
            Ok(ExitStatus::Fatal)
        } else {
            session.finish().map_err(transfer::transport_error)?;
            Err(error)
        }
    };
    let fatal = |session, error| abort(session, error, None);
    if order.len() != plan.rows.len() || !plan.errors.is_empty() {
        for message in &plan.errors {
            eprintln!("error: {message}");
        }
        if opts.plumbing
            && let Download::Wire(wire) = session
        {
            // builtin/send-pack.c returns -1 on match failure even if the receiver also fails.
            receiver_code(wire.abort_push())?;
            return Ok(ExitStatus::Negative);
        }
        session.finish().map_err(transfer::transport_error)?;
        failed_push(&opts, url)?;
        return Ok(ExitStatus::Failure);
    }
    // An unchanged tip needs neither pack bases nor an ancestry walk. Still
    // run lease resolution, child checks, pre-push and tracking updates.
    let unchanged = opts.depth == 0
        && matches!(plan.rows.as_slice(), [row] if !row.id.is_null()
            && advertised.get(plan.name(&row.dest)?) == Some(&row.id));
    if !unchanged {
        bases.extend(destinations().map(|(_, id)| id));
        bases.sort_unstable();
        bases.dedup();
        let mut present = Vec::new();
        store.probe(&bases, &mut present)?;
        let mut present = present.into_iter();
        bases.retain(|_| present.next() == Some(true));
    }
    let mut history = match tag_history {
        Some(history) => history,
        None if unchanged => fori_history::History::new(&store, Default::default()),
        None => graph()?,
    };
    let mut scratch = Vec::new();
    let mut expectations = BTreeMap::new();
    for candidate in &plan.rows {
        let name = plan.name(&candidate.dest)?;
        let local = tracking_name(&fetch, name, &mut scratch)?;
        let (expected, tracked) = leases.expected(&observed, name, local);
        if let Some(old) = expected {
            let tracking = tracked
                .filter(|_| {
                    !opts.force
                        && !candidate.force
                        && candidate.id != old
                        && advertised.get(name).copied().unwrap_or_else(Id::null) == old
                })
                .map(|name| name.as_bytes().to_vec());
            expectations.insert(name, Expectation { old, tracking });
        }
    }
    // apply_push_cas checks the filtered advertisement in receiver order,
    // even for tracking leases that will not authorize an outgoing command.
    let mut integrated = HashSet::new();
    if includes && leases.uses_tracking() && !observed.is_empty() {
        for (name, old) in destinations() {
            if old.is_null() || !name.starts_with(b"refs/") {
                continue;
            }
            let needed = expectations.get(name).and_then(|lease| lease.tracking.as_deref());
            let local = if let Some(local) = needed {
                RefName::qualified(local)?
            } else {
                if opts.preview || !leases.tracks(name) {
                    continue;
                }
                let Some(local) = tracking_name(&fetch, name, &mut scratch)? else { continue };
                if !observed.contains_key(local.as_bytes()) {
                    continue;
                }
                local
            };
            let walk = needed.map(|_| &mut history);
            if send::includes(&*refs, &store, walk, name, local, old, !opts.preview)?
                && needed.is_some()
                && initial.contains(name)
                && custom.is_none_or(|saved| saved.integrated.contains(name))
            {
                integrated.insert(name);
            }
        }
    }
    let stale = stale_leases(&*refs, expectations.values(), false)?;
    let mut rows = Vec::with_capacity(plan.rows.len());
    for candidate in &plan.rows {
        let name = plan.name(&candidate.dest)?;
        let old = advertised.get(name).copied().unwrap_or_else(Id::null);
        let change = Update { old, new: candidate.id, name };
        let lease = expectations.get(name);
        let expected = lease.map(|lease| lease.old);
        let force = opts.force || candidate.force;
        let check = lease.and_then(|lease| lease.tracking.as_deref()).map(RefName::qualified).transpose()?;
        let mut decision = if let Some(local) = check
            && stale.contains(local.as_bytes())
        {
            Decision::Reject(b"stale info")
        } else if includes && !old.is_null() && check.is_some() && !integrated.contains(name) {
            Decision::Reject(b"remote ref updated since checkout")
        } else {
            send::decide(&mut history, &store, &change, bases.binary_search(&old).is_ok(), force, expected)?
        };
        let source = plan.name(&candidate.source)?;
        if decision.send()
            && let (Some(saved), Some(local)) = (prior, check)
            && (changed_sources.contains(name) || !saved.allows_lease(local.as_bytes(), source, &change))
        {
            decision = Decision::Reject(b"stale info");
        }
        if decision.send()
            && let Download::Helper(batch) = &mut session
        {
            batch.prepare(&change, force || expected.is_some())?;
        }
        rows.push(Row { source, peerless: candidate.peerless, change, decision, refusal: None });
    }
    // Git remote.c:match_push_refs updates advertised refs in place and
    // appends new destinations in the order given on the command line.
    if rows.len() > 1 {
        for (i, (name, _)) in destinations().enumerate() {
            if let Some(slot) = order.get_mut(name) {
                *slot = i;
            }
        }
        rows.sort_by_key(|r| order.get(r.change.name).copied().unwrap_or(usize::MAX));
    }
    let storage = ctx.storage()?;
    let minimum = if unchanged && opts.verbosity == 0 && ctx.repo.config.get("core.abbrev").is_none() {
        // The ordinary up-to-date report contains no padded status row.
        7
    } else {
        revision::minimum(&ctx.repo.config, &store)?
    };
    // Never invoke a signer against an explicit opt-out or silently send
    // unsigned when the member would sign. Check both advertisements.
    if opts.group_signing_conflict && nonce.is_some() && rows.iter().any(|r| r.decision.send()) {
        session.finish().map_err(transfer::transport_error)?;
        return Err(Error::unsupported("--no-signed conflicts with push.gpgSign for a remote group"));
    }
    // send-pack checks capabilities for the entire ref list, even if no row
    // will be sent. An empty list and a child-only parent never reach that check.
    let empty = rows.is_empty() && destinations().next().is_none();
    let child_only = opts.recursion == Recursion::Only && matches!(&session, Download::Wire(_)) && direct()?;
    // Even without a hook, signing diagnostics must precede the atomic refusal.
    let defer_atomic = opts.atomic && opts.depth == 0 && preview.is_some();
    let mut atomic_error = None;
    if let Download::Wire(wire) = &session {
        let atomic = opts.atomic && !child_only;
        let direct_atomic = atomic && !empty && direct()?;
        if direct_atomic || rows.iter().any(|r| r.decision.send()) {
            let deleting = rows.iter().any(|r| r.decision.send() && r.change.new.is_null());
            if direct_atomic && (!opts.preview || defer_atomic) {
                // Only the atomic refusal can yield to a veto, never protocol or deletion checks.
                wire.check_push(false, deleting).map_err(transfer::transport_error)?;
                atomic_error = wire.check_push(true, false).err().map(transfer::transport_error);
            } else {
                // A fatal preview truncates the URL list even for an up-to-date peer.
                wire.check_push(atomic, deleting).map_err(transfer::transport_error)?;
            }
        }
    }
    if (defer_atomic || pin_leases)
        && let Some(saved) = preview.as_deref_mut()
    {
        if opts.preview {
            saved.atomic_error = atomic_error.take();
        }
        // An already refused parent can run its hook but must not discover or
        // publish child updates. A dry run still needs the child's own verdict.
        if saved.atomic_error.is_some() && opts.recursion == Recursion::Demand && !opts.dry {
            child_specs = None;
        }
        // Ordinary leases record the selection but check only the relevant
        // rows above. Recursive and deferred fatal checks still bind it all.
        if saved.atomic_error.is_none() && opts.recursion == Recursion::No && !(opts.preview && pin_leases) {
            preview = None;
        } else if !opts.preview {
            atomic_error = saved.atomic_error.take().or(atomic_error);
        }
    }
    // Without pre-push, the first real hook lookup can be after the peer has
    // accepted the commands. Validate only if a local transaction is planned.
    if opts.no_verify && track && !opts.dry && opts.recursion != Recursion::Only && !tracking.is_empty() {
        for row in &rows {
            if !matches!(row.decision, Decision::Reject(_))
                && tracking_name(tracking, row.change.name, &mut scratch)?.is_some()
            {
                session = checked(session, fori_repo::Hooks::check_tracking_config(&ctx.repo))?;
                break;
            }
        }
    }
    let required =
        fori_net::session::HelperPushOptions { force_if_includes: helper_options && includes, values: push_options };
    let mut push_options = push_options;
    let mut outgoing = rows.iter().filter(|r| r.decision.send()).peekable();
    match &mut session {
        Download::Helper(batch) if outgoing.peek().is_some() => {
            let leases = outgoing.filter_map(|r| {
                let name = r.change.name;
                expectations.get(name).map(|lease| (name, lease.old))
            });
            batch.prepare_options(leases, opts.atomic, required)?;
        }
        Download::Wire(wire)
            if (required.force_if_includes && wire.is_helper_export()
                || export_options && !push_options.is_empty())
                && outgoing.peek().is_some() =>
        {
            wire.prepare_export_options(required)?;
            push_options = &[];
        }
        _ => (),
    }
    if let Some(saved) = preview.as_deref_mut() {
        session = checked(session, saved.verify(ctx, &rows, &bases, &advertised, opts.preview))?;
    }
    let check_partial = partial && opts.preview;
    if check_partial || (child_specs.is_some() && (opts.preview || opts.dry || opts.recursion == Recursion::Only)) {
        let tips: Vec<_> =
            rows.iter().filter(|r| r.decision.send() && !r.change.new.is_null()).map(|r| r.change.new).collect();
        let mut objects = send::objects(&store, &shallow, &tips, &bases, session.remote_shallow(), false, walk)?;
        if check_partial {
            // A child cannot install a promisor pack while siblings are still being checked.
            objects.ids.extend(objects.bases);
            let mut present = Vec::new();
            store.probe(&objects.ids, &mut present)?;
            if present.contains(&false) {
                return Err(Error::unsupported("lazy fetch during submodule push"));
            }
        }
    }
    let child_plan = if let Some(specs) = child_specs {
        let prepare = || {
            // A previous nonrecursive push may already have sent the parent
            // commit but not its child. Include up-to-date tips in the check.
            let inspect: Vec<_> = rows
                .iter()
                .filter(|r| !matches!(r.decision, Decision::Reject(_)) && !r.change.new.is_null())
                .map(|r| r.change.new)
                .collect();
            children::Plan::prepare(ctx, &store, &inspect, &opts, remote.name, specs, push_options)
        };
        let plan = match preview {
            Some(saved) => saved.descendants(opts.preview, prepare),
            None => prepare().map(Some),
        };
        match plan {
            Ok(plan) => plan,
            Err(error) => {
                session.finish().map_err(transfer::transport_error)?;
                return Err(error);
            }
        }
    } else {
        None
    };
    if opts.preview {
        session.finish().map_err(transfer::transport_error)?;
        return Ok(ExitStatus::Success);
    }
    // A direct receiver can exit nonzero after reading just the flush. Keep
    // that verdict separate from write and wait errors, as for a full report.
    let finish = |session: Download<H>| -> Result<bool> {
        if matches!(&session, Download::Wire(_)) && direct()? {
            return Ok(receiver_code(session.finish())? != 0);
        }
        session.finish().map_err(transfer::transport_error)?;
        Ok(false)
    };
    if !opts.no_verify {
        let mut input = Vec::new();
        // Git transport.c:pre_push_hook_feed_stdin also reports some local rejections.
        for row in rows.iter().filter(|r| {
            r.decision.send()
                || matches!(r.decision, Decision::Reject(b"fetch first" | b"already exists" | b"needs force"))
        }) {
            if row.peerless {
                continue;
            }
            let src = if row.source.is_empty() { b"(delete)" } else { row.source };
            for part in [
                src,
                b" ",
                row.change.new.hex().as_bytes(),
                b" ",
                row.change.name,
                b" ",
                row.change.old.hex().as_bytes(),
                b"\n",
            ] {
                input.extend_from_slice(part);
            }
        }
        if ctx.hook(Hook::PrePush(OsStr::from_bytes(remote.name), OsStr::from_bytes(url), &input))? == Outcome::Veto {
            finish(session)?;
            failed_push(&opts, url)?;
            return Ok(ExitStatus::Failure);
        }
    }
    // A failed child push-check cannot be repaired by the hook. Stop before
    // checking send-pack capabilities or fetching missing parent objects.
    let mut child_plan = match child_plan {
        Some(children::Plan::Refused { path, error }) => return abort(session, error, Some(&path)),
        Some(children::Plan::Ready(plan)) => {
            if direct()? {
                match plan.missing_exclusion(ctx) {
                    Ok(Some((path, error))) => return abort(session, error, Some(path)),
                    Ok(None) => (),
                    Err(error) => session = checked(session, Err(error))?,
                }
            }
            Some(plan)
        }
        None => None,
    };
    // Git checks after the veto, before capability diagnostics or any lazy fetch.
    // Keep the final coverage check too: negotiation and signing can run callbacks.
    if opts.recursion == Recursion::Check
        && let Some(plan) = &child_plan
        && direct()?
    {
        match plan.unpushed(ctx) {
            Ok(true) => return fatal(session, Error::invalid("Aborting.")),
            Ok(false) => (),
            Err(error) => session = checked(session, Err(error))?,
        }
    }
    // A child dry run can fail before the parent's send-pack diagnostics. Never
    // let a known parent refusal authorize an actual child publication.
    let after_children = opts.recursion == Recursion::Demand
        && (opts.dry || atomic_error.is_none() && capability_error.is_none())
        && direct()?;
    let mut diagnose = || {
        // send-pack diagnoses signing before atomicity, then push options.
        if !empty && nonce.is_none() && opts.signed == Signing::IfAsked {
            eprintln!("warning: not sending a push certificate since the receiving end does not support --signed push");
        }
        if !(nonce.is_none() && opts.signed == Signing::Required)
            && let Some(error) = atomic_error.take()
        {
            return Some(error);
        }
        if !child_only && (!empty || opts.depth != 0) {
            return capability_error.map(Error::invalid);
        }
        None
    };
    if !after_children && let Some(error) = diagnose() {
        return fatal(session, error);
    }
    let mut atomic_rejection = None;
    if opts.atomic
        && opts.recursion != Recursion::Only
        && let Some(rejection) = rows.iter().find(|r| matches!(r.decision, Decision::Reject(_)))
    {
        // Git send-pack.c prints the remote.h status number before aborting.
        let code = match rejection.decision {
            Decision::Reject(b"non-fast-forward") => 2,
            Decision::Reject(b"already exists") => 3,
            Decision::Reject(b"fetch first") => 5,
            Decision::Reject(b"needs force") => 6,
            Decision::Reject(b"stale info") => 7,
            Decision::Reject(b"remote ref updated since checkout") => 9,
            _ => return Err(Error::invalid("unknown push rejection")),
        };
        atomic_rejection = Some((rejection.change.name, code));
        for row in rows.iter_mut().filter(|r| r.decision.send()) {
            row.decision = Decision::Reject(b"atomic push failed");
        }
    }
    let changes: Vec<_> = rows
        .iter()
        .filter(|r| r.decision.send())
        .map(|r| Update { old: r.change.old, new: r.change.new, name: r.change.name })
        .collect();
    // A promisor may refuse. Resolve the parent's required blobs before
    // publishing any child, never during the read-only preview.
    let mut refreshed = None;
    let publishing = !opts.dry && opts.recursion != Recursion::Only && !changes.is_empty();
    let selected = if publishing {
        let tips: Vec<_> = changes.iter().map(|c| c.new).filter(|id| !id.is_null()).collect();
        let mut negotiated = false;
        if negotiate && !tips.is_empty() {
            match negotiate_push(ctx, remote, url, &tips) {
                Ok(common) => {
                    negotiated = !common.is_empty();
                    bases.extend(common);
                    bases.sort_unstable();
                    bases.dedup();
                }
                Err(e) => eprintln!("warning: {e}\nwarning: push negotiation failed; proceeding anyway with push"),
            }
        }
        let mut objects =
            match send::objects(&store, &shallow, &tips, &bases, session.remote_shallow(), negotiated, walk) {
                Ok(objects) => objects,
                Err(error) => {
                    session.finish().map_err(transfer::transport_error)?;
                    return selection_failure(error, partial);
                }
            };
        // An advertised tree proves peer ownership, not local availability
        // as a delta source. Drop missing candidates before starting the pack.
        if opts.thin || partial {
            crate::pack_objects::available_bases(&store, &mut objects.bases)?;
        }
        if partial && opts.depth == 0 {
            match transfer::promisor::ensure(ctx, &store, objects.ids.clone()) {
                Ok(true) => refreshed = Some(ctx.objects::<H>()?),
                Ok(false) => (),
                Err(error) => {
                    session.finish().map_err(transfer::transport_error)?;
                    let status = selection_failure(error, partial)?;
                    failed_push(&opts, url)?;
                    return Ok(status);
                }
            }
        }
        verify_loose(refreshed.as_ref().unwrap_or(&store), &mut objects.ids)?;
        Some(objects)
    } else {
        None
    };
    let verify = || {
        // A callback can expire the integrating reflog entry or advance the
        // tracking log's cutoff without changing the tracking tip.
        if publishing && includes && !expectations.is_empty() {
            let mut checks = changes
                .iter()
                .filter(|change| !change.old.is_null())
                .filter_map(|change| Some((change, expectations.get(change.name)?.tracking.as_deref()?)))
                .peekable();
            if checks.peek().is_some() {
                let mut fresh = graph()?;
                for (change, local) in checks {
                    let tracking = RefName::qualified(local)?;
                    if !send::includes(&*refs, &store, Some(&mut fresh), change.name, tracking, change.old, false)? {
                        return Err(Error::invalid("tracking lease lost integration evidence during push"));
                    }
                }
            }
        }
        plan.verify_deletions(&*refs, &changes, &patterns)?;
        // Hooks and signers have already seen the command set. Do not drop
        // individual rows or silently replace their authorization on a race.
        if !expectations.is_empty() {
            let outgoing = changes.iter().filter_map(|change| expectations.get(change.name));
            if !stale_leases(&*refs, outgoing, true)?.is_empty() {
                return Err(Error::invalid("tracking lease changed during push"));
            }
        }
        Ok(())
    };
    let before_send = |session| checked(session, verify());
    // A rejected sibling must not let an accepted parent bypass its gitlinks.
    if let Some(plan) = &mut child_plan {
        session = before_send(session)?;
        let published = match plan.publish(ctx, opts.dry) {
            Ok(ExitStatus::Success) => Ok(()),
            Ok(_) => return fatal(session, Error::invalid("failed to push all needed submodules")),
            Err(error) => Err(error),
        };
        session = checked(session, published)?;
        if opts.recursion == Recursion::Only {
            // Keep real rejections and up-to-date rows for the normal porcelain trailer.
            rows.retain(|row| !row.decision.send());
        }
    }
    if after_children && let Some(error) = diagnose() {
        return fatal(session, error);
    }
    if let Some((name, code)) = atomic_rejection {
        eprintln!("error: atomic push failed for ref {}. status: {code}", String::from_utf8_lossy(name));
    }
    let reports;
    let mut rewrites = None;
    let mut exit_failed = false;
    let mut receiver = Ok(0);
    if let Some(send::Objects { ids, bases, names }) = selected {
        let store = refreshed.as_ref().unwrap_or(&store);
        let options = PackOptions {
            thin: opts.thin,
            delta_base_offset: matches!(&session, Download::Wire(wire) if wire.supports_offset_deltas()),
            compression: storage.pack_compression,
            threads: storage.pack_threads.unwrap_or_default(),
            ..Default::default()
        };
        let certificate =
            nonce.as_deref().map(|n| certificate::sign(ctx, url, n, push_options, &changes)).transpose()?;
        // A signer can invalidate a child's tracking evidence after publication.
        if let Some(plan) = child_plan.filter(|_| certificate.is_some()) {
            session = checked(session, plan.check_coverage(ctx))?;
        }
        // A hook, submodule push or signer can run after the first check.
        let outcome = match before_send(session)? {
            Download::Helper(batch) => Ok(batch.push(&changes, opts.atomic)?),
            Download::Bundle(_) => return Err(Error::unsupported("push to bundle")),
            Download::Wire(session) => session.with_certificate(certificate).push_outcome(
                diagnostics,
                &changes,
                opts.atomic,
                push_options,
                &shallow,
                |stdin| {
                    let progress =
                        opts.progress.unwrap_or_else(|| !opts.quiet && io::IsTerminal::is_terminal(&io::stderr()));
                    if progress {
                        let count = ids.len() + if opts.thin { bases.len() } else { 0 };
                        eprintln!("Enumerating objects: {count}, done.");
                        crate::pack_objects::progress("Counting", count);
                    }
                    let mut writer = crate::pack_objects::PackOutput { sink: io::BufWriter::new(stdin), bytes: 0 };
                    let (_, stats) = store
                        .write_named_pack_stats(&ids, &bases, &names, &options, &mut writer)
                        .map_err(|error| match error.reason() {
                            fori_core::Reason::Io { source, .. } => io::Error::new(source.kind(), error),
                            _ => io::Error::other(error),
                        })?;
                    writer.flush()?;
                    let count = stats.objects;
                    if progress && count != 0 {
                        if matches!(walk, send::Walk::ByPath) {
                            eprintln!("Compressing objects by path: {count}, done.");
                        } else if stats.candidates > 1 {
                            crate::pack_objects::progress("Compressing", stats.candidates);
                        }
                        let bytes = writer.bytes;
                        let size = if bytes > 1024 {
                            format!("{:.2} KiB", bytes as f64 / 1024.0)
                        } else {
                            format!("{bytes} bytes")
                        };
                        eprintln!("Writing objects: 100% ({count}/{count}), {size}, done.");
                        eprintln!(
                            "Total {count} (delta {}), reused {} (delta {})",
                            stats.deltas, stats.reused, stats.reused_deltas
                        );
                    }
                    fori_core::trace::number("pack-objects", "write_pack_file/wrote_bytes", writer.bytes);
                    fori_core::trace::number("pack-objects", "write_pack_file/wrote", count);
                    Ok(())
                },
            ),
        };
        if let Err(error) = &outcome
            && opts.plumbing
            && let [row] = rows.as_mut_slice()
            && fori_net::session::push::invalid_report_status(error)
        {
            // Only a single pending command is unambiguous without a parsed report.
            eprintln!("error: invalid ref status from remote");
            row.refusal = Some(Refusal::Missing);
            exit_failed = true;
        } else {
            let exit;
            (reports, exit) = outcome.map_err(transfer::transport_error)?;
            // A failing wrapper can still have forwarded the full receive-pack
            // report. Keep those decisions for tracking, never retry the push.
            exit_failed = reports.unpack_failed;
            if opts.plumbing {
                receiver = receiver_code(exit);
            } else {
                exit_failed |= exit.is_err();
            }
            for (row, status) in rows.iter_mut().filter(|r| r.decision.send()).zip(reports.statuses) {
                row.refusal = match status {
                    Status::Accepted => None,
                    Status::Missing => Some(Refusal::Missing),
                    Status::Rejected(reason) | Status::UnpackFailed(reason) => Some(Refusal::Rejected(reason)),
                };
            }
            rewrites = Some(&reports.rewrites);
        }
    } else if empty && opts.recursion != Recursion::Only {
        let direct = direct()?;
        eprintln!("No refs in common and none specified; doing nothing.\nPerhaps you should specify a branch.");
        if direct && let Download::Wire(wire) = session {
            let code = receiver_code(wire.abort_push())?;
            if opts.plumbing {
                receiver = Ok(code);
            } else if code != 0 {
                failed_push(&opts, url)?;
                return Ok(ExitStatus::Failure);
            }
        } else {
            session.finish().map_err(transfer::transport_error)?;
            return Ok(ExitStatus::Failure);
        }
    } else if opts.plumbing {
        receiver = Ok(receiver_code(session.finish())?);
    } else {
        exit_failed = finish(session)? && !child_only;
    }
    let branches = setup.then(|| upstream::branches(&rows, head, &plan));
    // Helpers need the submitted command, not its tracking destinations. Stage
    // the receipt until rewritten() has validated every reported name.
    let mut helper_output = Vec::new();
    let helper = opts
        .helper_status
        .then(|| helper_status(destinations().map(|(name, _)| name), &rows, rewrites, &mut helper_output));
    if let Some(rewrites) = rewrites {
        rows = rewritten(rows, rewrites)?;
    }
    let out = &mut receipts.output;
    // A local lock failure cannot undo a remote receipt. Keep the status
    // rows, but withhold Done until local bookkeeping succeeds.
    let mut result = if let Some(status) = helper {
        if out.is_empty() {
            *out = helper_output;
        } else {
            out.append(&mut helper_output);
        }
        Ok(status)
    } else {
        report(minimum, &store, &transfer::anonymize(url), &rows, &opts, out, exit_failed)
    };
    if let Some(branches) = branches {
        upstream::install(ctx, &opts, remote.name, &branches, auto_setup, receipts)?;
    }
    if !opts.dry && track && opts.recursion != Recursion::Only {
        // --atomic applies to receive-pack. Each local tracking update has
        // its own reference transaction, including hook and reflog effects.
        for row in &rows {
            if let Some(name) = tracking_name(tracking, row.change.name, &mut scratch)?
                && row.refusal.is_none()
                && !matches!(row.decision, Decision::Reject(_))
            {
                let change = if row.change.new.is_null() { Change::Delete } else { Change::Set(row.change.new) };
                let edit = Edit {
                    name,
                    change,
                    expected: transfer::updates::expected(&observed, name.as_bytes()),
                    follow: Follow::Dereference,
                    message: b"update by push",
                };
                if opts.verbosity > 0 {
                    // A failed progress write must not prevent the remaining tracking updates.
                    result = result.and_then(|status| {
                        diagnostic(&[b"updating local tracking ref '", name.as_bytes(), b"'\n"])?;
                        Ok(status)
                    });
                }
                transfer::updates::publish_tracking(ctx, &*refs, &[edit], &[])?;
            }
        }
    }
    let result = result?;
    // Git transport.c: a per-ref hook rejection completes the protocol;
    // an unpack failure does not get the final porcelain marker.
    if opts.porcelain && !exit_failed {
        receipts.output.extend_from_slice(b"Done\n");
    }
    if opts.plumbing {
        // builtin/send-pack.c combines the send result with finish_connect, even on rejection.
        let send = if exit_failed { ExitStatus::Negative } else { result };
        let code = send.code() | receiver?;
        if code == 0 && rows.iter().all(|row| row.decision == Decision::Same) {
            eprintln!("Everything up-to-date");
        }
        return Ok(if code == 0 { ExitStatus::Success } else { ExitStatus::Code(code) });
    }
    if result == ExitStatus::Failure {
        failed_push(&opts, url)?;
    } else if !opts.porcelain && !opts.quiet && rows.iter().all(|row| row.decision == Decision::Same) {
        diagnostic(&[b"Everything up-to-date\n"])?;
    }
    let rejected = rows
        .iter()
        .filter(|r| r.decision == Decision::Reject(b"non-fast-forward"))
        .max_by_key(|r| r.change.name == head);
    let has = |reason| rows.iter().any(|r| r.decision == Decision::Reject(reason));
    let key = match rejected {
        Some(row) if row.change.name == head => "advice.pushnonffcurrent",
        Some(_) => "advice.pushnonffmatching",
        None if has(b"already exists") => "advice.pushalreadyexists",
        None if has(b"fetch first") => "advice.pushfetchfirst",
        None if has(b"needs force") => "advice.pushneedsforce",
        None if has(b"remote ref updated since checkout") => "advice.pushrefneedsupdate",
        None => return Ok(result),
    };
    if send::advice(ctx, key)?
        && config.boolean("advice.pushupdaterejected", true)?
        && config.boolean("advice.pushnonfastforward", true)?
    {
        // Git builtin/push.c: rejected non-fast-forward advice.
        let hint = |message: &str| eprintln!("{}", send::hints(&advice, message));
        if key == "advice.pushalreadyexists" {
            hint("hint: Updates were rejected because the tag already exists in the remote.");
            return Ok(result);
        } else if key == "advice.pushneedsforce" {
            hint(
                "hint: You cannot update a remote ref that points at a non-commit object,\nhint: or update a remote ref to make it point at a non-commit object,\nhint: without using the '--force' option.",
            );
            return Ok(result);
        } else if key == "advice.pushrefneedsupdate" {
            hint(
                "hint: Updates were rejected because the tip of the remote-tracking branch has\nhint: been updated since the last checkout. If you want to integrate the\nhint: remote changes, use 'git pull' before pushing again.",
            );
        } else if key == "advice.pushfetchfirst" {
            hint(
                "hint: Updates were rejected because the remote contains work that you do not\nhint: have locally. This is usually caused by another repository pushing to\nhint: the same ref. If you want to integrate the remote changes, use\nhint: 'git pull' before pushing again.",
            );
        } else if key == "advice.pushnonffcurrent" {
            hint(
                "hint: Updates were rejected because the tip of your current branch is behind\nhint: its remote counterpart. If you want to integrate the remote changes,\nhint: use 'git pull' before pushing again.",
            );
        } else {
            hint(
                "hint: Updates were rejected because a pushed branch tip is behind its remote\nhint: counterpart. If you want to integrate the remote changes, use 'git pull'\nhint: before pushing again.",
            );
        }
        hint("hint: See the 'Note about fast-forwards' in 'git push --help' for details.");
    }
    Ok(result)
}

fn verify_boundary<H: HashKind>(path: &std::path::Path, expected: &[Id<H>]) -> Result<()> {
    if transfer::shallow::read::<H>(path)? != expected {
        return Err(Error::invalid("shallow boundary changed during push"));
    }
    Ok(())
}

#[test]
fn removed_shallow_boundary_cannot_authorize_a_send() -> Result<()> {
    let dir = crate::effects::claim::Claimed::scratch(None)?;
    let path = dir.path().join("shallow");
    verify_boundary::<Sha1>(&path, &[])?;
    let old =
        Id::<Sha1>::from_hex(b"1111111111111111111111111111111111111111").ok_or_else(|| Error::invalid("test ID"))?;
    assert!(matches!(verify_boundary(&path, &[old]), Err(e) if e.to_string().contains("shallow boundary changed")));
    assert!(!path.exists());
    Ok(())
}

// A streamed pack commits its count before writing any payload. Verify loose
// names first so the receiver can assess missing links per ref without a short pack.
fn verify_loose<H: HashKind>(store: &ObjectStore<H>, ids: &mut Vec<Id<H>>) -> Result<()> {
    let packed = store.pack_membership()?;
    let mut reader = store.reader();
    let mut missing = std::collections::HashSet::new();
    for id in ids.iter() {
        if !packed(id)?
            && let Err(error) = reader.stream(id, &mut io::sink())
        {
            if !error.is_hash_path_mismatch() {
                return Err(error);
            }
            eprintln!("error: {id}: {error}");
            missing.insert(*id);
        }
    }
    if !missing.is_empty() {
        ids.retain(|id| !missing.contains(id));
    }
    Ok(())
}

fn negotiate_push<H: HashKind>(
    ctx: &Context<'_>,
    remote: &config::Remote<'_>,
    url: &[u8],
    outgoing: &[Id<H>],
) -> Result<std::collections::BTreeSet<Id<H>>> {
    let config = &ctx.repo.config;
    let tips = remote.field(config, b".negotiationrestrict")?;
    let outgoing = if tips.is_empty() { outgoing } else { &[] };
    let include = remote.field(config, b".negotiationinclude")?;
    // Probe the actual push endpoint, not the fetch URL of a split remote.
    transfer::negotiate::probe(ctx, push_dir(ctx), &config::Remote::new(url, url.to_vec()), &tips, &include, outgoing)
}

fn selection_failure(error: Error, partial: bool) -> Result<ExitStatus> {
    // A promised tree may be absent during the positive walk. The general
    // walk reports a bad tree, while the linear walk returns the missing ID.
    if partial && matches!(error.reason(), fori_core::Reason::Invalid(_) | fori_core::Reason::Missing(_)) {
        eprintln!("error: {error}");
        return Ok(ExitStatus::Failure);
    }
    Err(error)
}

#[test]
fn promised_tree_failure_is_not_a_fatal_command_error() {
    for error in [Error::invalid("bad tree object"), fori_core::Reason::Missing(String::new()).into()] {
        assert!(matches!(selection_failure(error, true), Ok(ExitStatus::Failure)));
    }
    assert!(selection_failure(Error::invalid("bad tree object"), false).is_err());
    assert!(selection_failure(Error::unsupported("object selection"), true).is_err());
}

fn helper_status<'a, H: HashKind>(
    destinations: impl Iterator<Item = &'a [u8]>,
    rows: &[Row<'_, H>],
    rewrites: Option<&HashMap<usize, Vec<Rewrite<H>>>>,
    out: &mut Vec<u8>,
) -> ExitStatus {
    let mut remaining: HashMap<_, _> = rows.iter().map(|r| (r.change.name, r)).collect();
    let mut failure = false;
    // Rows are in advertisement order followed by new destinations. Only
    // commands actually sent occupy slots in the receiver's report table.
    let mut sent = 0;
    let mut emit = |name: &[u8], row: Option<&Row<'_, H>>| {
        let (ok, message): (bool, &[u8]) = match row {
            None => (false, b"no match"),
            Some(row) => {
                if row.decision.send() {
                    let reports = rewrites.and_then(|table| table.get(&sent));
                    sent += 1;
                    if row.refusal.is_none()
                        && let Some(reports) = reports
                        && !reports.is_empty()
                    {
                        for report in reports {
                            helper_report(out, name, report);
                        }
                        return;
                    }
                }
                let result = match (&row.refusal, row.decision) {
                    (Some(Refusal::Missing), _) => (false, b"expecting report".as_slice()),
                    (Some(reason), _) => (false, reason.message()),
                    // The locally rejected command carries the error, not its unsent siblings.
                    (_, Decision::Reject(b"atomic push failed")) => return,
                    (_, Decision::Reject(b"non-fast-forward")) => (false, b"non-fast forward".as_slice()),
                    (_, Decision::Reject(reason)) => (false, reason),
                    (_, Decision::Same) => (true, b"up to date".as_slice()),
                    _ => (true, b"".as_slice()),
                };
                failure |= !result.0;
                result
            }
        };
        out.extend_from_slice(if ok { b"ok " } else { b"error " });
        out.extend_from_slice(name);
        if !message.is_empty() {
            out.push(b' ');
            fori_diff::quote_path(out, message, true);
        }
        out.push(b'\n');
    };
    for name in destinations {
        emit(name, remaining.remove(name));
    }
    for row in rows {
        if remaining.contains_key(row.change.name) {
            emit(row.change.name, Some(row));
        }
    }
    if failure { ExitStatus::Failure } else { ExitStatus::Success }
}

fn helper_report<H: HashKind>(out: &mut Vec<u8>, command: &[u8], report: &Rewrite<H>) {
    let mut line = |prefix: &[u8], value: &[u8]| {
        out.extend_from_slice(prefix);
        out.extend_from_slice(value);
        out.push(b'\n');
    };
    line(b"ok ", command);
    if let Some(name) = &report.name {
        line(b"option refname ", name);
    }
    if let Some(old) = report.old {
        line(b"option old-oid ", old.hex().as_bytes());
    }
    if let Some(new) = report.new {
        line(b"option new-oid ", new.hex().as_bytes());
    }
    if report.forced {
        out.extend_from_slice(b"option forced-update\n");
    }
}

fn pretty(name: &[u8]) -> &[u8] {
    [b"refs/heads/".as_slice(), b"refs/tags/", b"refs/remotes/"]
        .iter()
        .find_map(|p| name.strip_prefix(*p))
        .unwrap_or(name)
}

fn diagnostic(parts: &[&[u8]]) -> Result<()> {
    let mut err = io::stderr().lock();
    for part in parts {
        err.write_all(part).map_err(crate::output_error)?;
    }
    Ok(())
}

fn failed_push(opts: &Options<'_, impl HashKind>, url: &[u8]) -> Result<()> {
    diagnostic(&[
        opts.errors.slot("error", b"\x1b[31m"),
        b"error: failed to push some refs to '",
        &transfer::anonymize(url),
        b"'\n",
        opts.errors.slot("reset", opts.errors.reset()),
    ])
}

fn report<H: HashKind>(
    minimum: usize,
    store: &ObjectStore<H>,
    url: &[u8],
    rows: &[Row<'_, H>],
    opts: &Options<'_, H>,
    out: &mut Vec<u8>,
    exit_failed: bool,
) -> Result<ExitStatus> {
    let failed = |row: &Row<'_, H>| row.refusal.is_some() || matches!(row.decision, Decision::Reject(_));
    let rejected = rows.iter().any(failed);
    let failure = exit_failed || rejected;
    let quiet = opts.quiet && !rejected;
    let width = 2 * minimum.min(2 * H::LEN) + 3;
    let mut header = false;
    let mut data = Vec::new();
    for group in 0..3 {
        for row in rows {
            let category = if failed(row) {
                2
            } else if row.decision == Decision::Same {
                0
            } else {
                1
            };
            if quiet || group != category || !opts.porcelain && category == 0 && opts.verbosity == 0 {
                continue;
            }
            if !header {
                data.extend_from_slice(b"To ");
                data.extend_from_slice(url);
                data.push(b'\n');
                header = true;
            }
            let flag = if failed(row) {
                b'!'
            } else {
                match row.decision {
                    Decision::Same => b'=',
                    Decision::Create => b'*',
                    Decision::Delete => b'-',
                    Decision::Force => b'+',
                    _ => b' ',
                }
            };
            if opts.porcelain {
                data.push(flag);
                data.push(b'\t');
                if row.source.is_empty() && !row.peerless && matches!(row.decision, Decision::Reject(_)) {
                    data.extend_from_slice(b"(delete)");
                } else {
                    data.extend_from_slice(row.source);
                }
                data.push(b':');
                data.extend_from_slice(row.change.name);
                data.push(b'\t');
            } else {
                data.push(b' ');
                if failed(row) {
                    data.extend_from_slice(opts.transport.slot("rejected", b"\x1b[31m"));
                }
                data.extend_from_slice(&[flag, b' ']);
            }
            let start = data.len();
            let mut detail = None;
            if let Some(reason) = &row.refusal {
                data.extend_from_slice(match reason {
                    Refusal::Missing => b"[remote failure]",
                    Refusal::Rejected(_) => b"[remote rejected]",
                });
                detail = Some(reason.message());
            } else {
                match row.decision {
                    Decision::Same => data.extend_from_slice(b"[up to date]"),
                    Decision::Create if row.change.name.starts_with(b"refs/tags/") => {
                        data.extend_from_slice(b"[new tag]")
                    }
                    Decision::Create if row.change.name.starts_with(b"refs/heads/") => {
                        data.extend_from_slice(b"[new branch]")
                    }
                    Decision::Create => data.extend_from_slice(b"[new reference]"),
                    Decision::Delete => data.extend_from_slice(b"[deleted]"),
                    Decision::Reject(reason) => {
                        data.extend_from_slice(b"[rejected]");
                        detail = Some(reason);
                    }
                    Decision::Advance | Decision::Force => {
                        let force = row.decision == Decision::Force;
                        let (old, new) = (row.change.old, row.change.new);
                        data.extend_from_slice(revision::abbreviated(store, old, &old.hex(), minimum)?);
                        data.extend_from_slice(if force { b"..." } else { b".." });
                        data.extend_from_slice(revision::abbreviated(store, new, &new.hex(), minimum)?);
                        if force {
                            detail = Some(b"forced update");
                        }
                    }
                }
            }
            if !opts.porcelain {
                data.extend(std::iter::repeat_n(b' ', width.saturating_sub(data.len() - start)));
                if failed(row) {
                    data.extend_from_slice(opts.transport.slot("reset", opts.transport.reset()));
                }
                data.push(b' ');
                if !row.source.is_empty() {
                    data.extend_from_slice(pretty(row.source));
                    data.extend_from_slice(b" -> ");
                }
                data.extend_from_slice(pretty(row.change.name));
            }
            if let Some(detail) = detail {
                data.extend_from_slice(b" (");
                data.extend_from_slice(detail);
                data.push(b')');
            }
            data.push(b'\n');
        }
    }
    if opts.porcelain {
        out.extend_from_slice(&data);
    } else {
        io::stderr().lock().write_all(&data).map_err(crate::output_error)?;
    }
    Ok(if failure { ExitStatus::Failure } else { ExitStatus::Success })
}
