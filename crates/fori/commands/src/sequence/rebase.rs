//! Rebase uses the pick planner. A run with no observers builds its full
//! chain of commit bodies before writing anything. The starting checkout
//! and the final tree, rather than every temporary tree, cross the index.
use super::{Action, Options, Ready, Redundant, Replay, message, plan, record};
use crate::{
    Context, ExitStatus,
    commit::Cleanup,
    effects::{
        hooks::{Hook, Outcome as HookOutcome},
        message::Message,
        refs, sequence as state,
    },
    merge,
    prune_packed::Stamp,
    ranges, revision, stage, switch,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_history::{Commit, Need, Page};
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let result = fori_index::buffers::reuse(|| {
        crate::commit::Auto::settings(ctx).and_then(|upkeep| match ctx.repo.layout.format {
            Format::Sha1 => execute::<Sha1>(ctx, args, b"", None, upkeep),
            Format::Sha256 => execute::<Sha256>(ctx, args, b"", None, upkeep),
        })
    });
    crate::pull::autostash::report_rebase(ctx, result).inspect_err(|e| super::recovery(e, "rebase", args))
}

#[derive(Default)]
struct Request<'a> {
    strategy: super::strategy::Strategy,
    root: bool,
    apply: bool,
    rerere_auto: Option<bool>,
    keep_base: bool,
    fork_point: bool,
    no_verify: bool,
    interactive: bool,
    autostash: bool,
    update_refs: bool,
    merges: bool,
    autosquash: bool,
    exec: Vec<&'a [u8]>,
    reschedule: bool,
    upstream: &'a [u8],
    other: Option<&'a [u8]>,
    onto: &'a [u8],
    action: &'a [u8],
    signoff: bool,
    signing: Option<Vec<u8>>,
    trailers: Vec<Vec<u8>>,
    patch: Vec<OsString>,
    author_date: bool,
    ignore_date: bool,
    cousins: bool,
    quiet: bool,
    stat: bool,
    verbose: Option<crate::diff_tree::LogDiff>,
    reapply: bool,
    redundant: Redundant,
    discard_empty: bool,
    checkout_hook: bool,
    detach_first: bool,
    commit_hook: bool,
    force: bool,
}
pub(crate) fn has_hook(ctx: &Context<'_>, name: &str) -> Result<bool> {
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    Ok(hooks.configured(name)?.next().is_some() || hooks.find(name).is_some())
}
fn parse<'a>(ctx: &Context<'_>, args: &'a [OsString], warn: bool) -> Result<Option<Request<'a>>> {
    let mut apply = false;
    let mut autostash = ctx.repo.config.boolean("rebase.autostash", false)?;
    let mut update_refs = None;
    let mut autosquash = None;
    let mut stat = ctx.repo.config.boolean("rebase.stat", false)?;
    let mut verbose = false;
    let mut signing = ctx.repo.config.boolean("commit.gpgsign", false)?.then(Vec::new);
    let mut cousins = ctx.repo.config.get("rebase.rebasemerges") == Some(b"rebase-cousins");
    let configured_merges = cousins
        || ctx.repo.config.get("rebase.rebasemerges") == Some(b"no-rebase-cousins")
        || ctx.repo.config.boolean("rebase.rebasemerges", false)?;
    let mut merges = None;
    if ctx.repo.config.get("i18n.commitencoding").is_some() {
        return Err(Error::unsupported("rebase configuration"));
    }
    let mut args = args.iter().map(|s| s.as_bytes());
    let mut onto = None;
    let mut upstream = None;
    let mut other = None;
    let mut signoff = false;
    let mut author_date = false;
    let mut ignore_date = false;
    let mut quiet = false;
    let mut reapply = None;
    let mut strategy = super::strategy::Strategy::default();
    let mut empty = None;
    let mut discard_empty = false;
    let mut force = false;
    let mut root = false;
    let mut patch = Vec::new();
    let mut merge_only = false;
    let mut strategy_name = None;
    let mut strategy_options = Vec::new();
    let mut ignore_whitespace = false;
    let mut rerere_auto = None;
    let mut keep_base = false;
    let mut fork_point = None;
    let mut no_verify = false;
    let mut interactive = false;
    let mut exec = Vec::new();
    let mut reschedule = None;
    let mut trailers = Vec::new();
    let mut options = true;
    let mut cluster: &[u8] = b"";
    loop {
        let mut attached = None;
        let mut long = None;
        if cluster.is_empty() {
            let Some(raw) = args.next() else { break };
            if options && raw == b"--" {
                options = false;
                continue;
            }
            if !options || !raw.starts_with(b"-") || raw == b"-" {
                if upstream.is_none() {
                    upstream = Some(raw);
                } else if other.replace(raw).is_some() {
                    return Ok(usage::invalid(warn));
                }
                continue;
            }
            if raw.starts_with(b"--") {
                long = Some(raw);
            } else {
                cluster = raw.strip_prefix(b"-").unwrap_or_default();
            }
        }
        let arg: &[u8] = if let Some(raw) = long {
            raw
        } else {
            let Some((&flag, rest)) = cluster.split_first() else { return Ok(usage::invalid(warn)) };
            cluster = rest;
            match flag {
                b'f' => b"--force-rebase",
                b'q' => b"--quiet",
                b'v' => b"--verbose",
                b'n' => b"--no-stat",
                b'm' => b"--merge",
                b'i' => b"--interactive",
                b'k' => b"--keep-empty",
                b'p' => b"--preserve-merges",
                // An optional mode consumes the rest of this word, never the next one.
                b'r' => {
                    attached = (!rest.is_empty()).then_some(rest);
                    cluster = b"";
                    b"--rebase-merges"
                }
                b'x' | b's' | b'X' | b'C' => {
                    attached = if rest.is_empty() { args.next() } else { Some(rest) };
                    if attached.is_none() {
                        if warn {
                            eprintln!("error: switch `{}' requires a value", char::from(flag));
                        }
                        return Ok(None);
                    }
                    cluster = b"";
                    match flag {
                        b'x' => b"--exec",
                        b's' => b"--strategy",
                        b'X' => b"--strategy-option",
                        _ => b"-C",
                    }
                }
                b'S' => {
                    signing = Some(std::mem::take(&mut cluster).to_vec());
                    continue;
                }
                b'h' => return Err(Error::unsupported("rebase option")),
                _ => {
                    if warn {
                        eprintln!("error: unknown switch `{}'", char::from(flag));
                    }
                    return Ok(usage::invalid(warn));
                }
            }
        };
        match arg {
            b"--onto" => onto = Some(args.next().ok_or_else(|| Error::invalid("missing --onto argument"))?),
            b"--reschedule-failed-exec" => reschedule = Some(true),
            b"--no-reschedule-failed-exec" => reschedule = Some(false),
            b"--no-trailer" => trailers.clear(),
            _ if arg == b"--trailer" || arg.starts_with(b"--trailer=") => {
                let value = arg
                    .strip_prefix(b"--trailer=")
                    .or_else(|| args.next())
                    .ok_or_else(|| Error::invalid("missing --trailer argument"))?;
                if value.is_empty() {
                    return Err(Error::invalid("empty --trailer argument"));
                }
                let separators = ctx.repo.config.get("trailer.separators").unwrap_or(b":");
                if value.first().is_some_and(|c| *c == b'=' || separators.contains(c)) {
                    return Err(Error::invalid("invalid trailer: missing key before separator"));
                }
                if value.contains(&b'\n') {
                    return Err(Error::unsupported("multiline rebase trailer"));
                }
                trailers.push(value.to_vec());
            }
            b"--signoff" => signoff = true,
            b"--no-signoff" => signoff = false,
            _ if let Some(value) = super::signing_option(arg) => signing = value,
            b"--ignore-whitespace" => ignore_whitespace = true,
            b"--committer-date-is-author-date" => author_date = true,
            b"--no-committer-date-is-author-date" => author_date = false,
            b"--reset-author-date" | b"--ignore-date" => ignore_date = true,
            b"--no-reset-author-date" | b"--no-ignore-date" => ignore_date = false,
            b"--reapply-cherry-picks" => reapply = Some(true),
            b"--no-reapply-cherry-picks" => reapply = Some(false),
            b"--keep-empty" | b"--no-keep-empty" => {
                merge_only = true;
                discard_empty = arg == b"--no-keep-empty";
            }
            _ if arg == b"--empty" || arg.starts_with(b"--empty=") => {
                let value = arg
                    .strip_prefix(b"--empty=")
                    .or_else(|| args.next())
                    .ok_or_else(|| Error::invalid("missing --empty argument"))?;
                empty = Some(if value.eq_ignore_ascii_case(b"keep") {
                    Redundant::Keep
                } else if value.eq_ignore_ascii_case(b"drop") {
                    Redundant::Drop
                } else if value.eq_ignore_ascii_case(b"stop") {
                    Redundant::Stop
                } else if value.eq_ignore_ascii_case(b"ask") {
                    if warn {
                        eprintln!("warning: --empty=ask is deprecated; use '--empty=stop' instead.");
                    }
                    Redundant::Stop
                } else {
                    return Err(Error::invalid(format!(
                        "unrecognized empty type '{}'; valid values are \"drop\", \"keep\", and \"stop\".",
                        String::from_utf8_lossy(value)
                    )));
                });
            }
            b"--force-rebase" | b"--no-ff" => force = true,
            b"--no-force-rebase" | b"--ff" => force = false,
            b"--quiet" | b"--no-verbose" => {
                quiet = true;
                verbose = false;
                stat = false;
            }
            b"--verbose" | b"--no-quiet" => {
                quiet = false;
                verbose = true;
                stat = true;
            }
            b"--stat" => stat = true,
            b"--no-stat" => stat = false,
            b"--merge" => merge_only = true,
            b"--apply" => apply = true,
            b"-C" => {
                let value = attached.unwrap_or_default();
                if !value.iter().all(u8::is_ascii_digit) {
                    return Err(Error::invalid("switch `C' expects a numerical value"));
                }
                patch.push(OsString::from(std::ffi::OsStr::from_bytes(&[b"-C".as_slice(), value].concat())));
            }
            _ if arg == b"--whitespace" || arg.starts_with(b"--whitespace=") => {
                let value = arg.strip_prefix(b"--whitespace=").or_else(|| args.next()).unwrap_or_default();
                if !matches!(value, b"" | b"warn" | b"nowarn" | b"error" | b"error-all" | b"fix" | b"strip") {
                    return Err(Error::invalid(format!(
                        "Invalid whitespace option: '{}'",
                        String::from_utf8_lossy(value)
                    )));
                }
                patch.push(OsString::from(std::ffi::OsStr::from_bytes(&[b"--whitespace=".as_slice(), value].concat())));
            }
            b"--interactive" => interactive = true,
            b"--preserve-merges" => {
                return Err(Error::invalid(
                    "--preserve-merges was replaced by --rebase-merges\nNote: Your `pull.rebase` configuration may also be set to 'preserve',\nwhich is no longer supported; use 'merges' instead",
                ));
            }
            b"--no-exec" => exec.clear(),
            b"--no-strategy" => strategy_name = None,
            b"--no-strategy-option" => strategy_options.clear(),
            b"--exec" | b"--strategy" | b"--strategy-option" => {
                let Some(value) = attached.or_else(|| args.next()) else {
                    if warn {
                        eprintln!(
                            "error: option `{}' requires a value",
                            String::from_utf8_lossy(arg).trim_start_matches('-')
                        );
                    }
                    return Ok(None);
                };
                match arg {
                    b"--exec" => exec.push(value),
                    b"--strategy" => strategy_name = Some(value),
                    _ => strategy_options.push(value),
                }
            }
            _ if let Some(value) = arg.strip_prefix(b"--exec=") => exec.push(value),
            _ if let Some(value) = arg.strip_prefix(b"--strategy=") => strategy_name = Some(value),
            _ if let Some(value) = arg.strip_prefix(b"--strategy-option=") => strategy_options.push(value),
            b"--root" => root = true,
            b"--keep-base" => keep_base = true,
            b"--fork-point" => fork_point = Some(true),
            b"--no-fork-point" => fork_point = Some(false),
            b"--no-autostash" => autostash = false,
            b"--autostash" => autostash = true,
            b"--update-refs" => update_refs = Some(true),
            b"--no-rebase-merges" => {
                merges = Some(false);
                cousins = false;
            }
            _ if arg == b"--rebase-merges" || arg.starts_with(b"--rebase-merges=") => {
                merges = Some(true);
                cousins = match attached.or_else(|| arg.strip_prefix(b"--rebase-merges=")) {
                    None | Some(b"no-rebase-cousins") => false,
                    Some(b"rebase-cousins") => true,
                    Some(b"") => {
                        if warn {
                            eprintln!(
                                "warning: --rebase-merges with an empty string argument is deprecated and will stop working in a future version of Git. Use --rebase-merges without an argument instead, which does the same thing."
                            );
                        }
                        false
                    }
                    Some(value) => {
                        return Err(Error::invalid(format!(
                            "Unknown rebase-merges mode: {}",
                            String::from_utf8_lossy(value)
                        )));
                    }
                };
            }
            b"--no-update-refs" => update_refs = Some(false),
            b"--autosquash" => autosquash = Some(true),
            b"--no-autosquash" => autosquash = Some(false),
            b"--rerere-autoupdate" => rerere_auto = Some(true),
            b"--no-rerere-autoupdate" => rerere_auto = Some(false),
            b"--no-verify" => no_verify = true,
            b"--verify" => no_verify = false,
            _ if arg.starts_with(b"--onto=") => onto = arg.strip_prefix(b"--onto="),
            // Standalone control actions were dispatched before parsing.
            b"--continue" | b"--skip" | b"--abort" | b"--quit" | b"--edit-todo" | b"--show-current-patch" => {
                return Ok(usage::invalid(warn));
            }
            _ => return Err(Error::unsupported("rebase option")),
        }
    }
    // Validate backend combinations before handing off unsupported patch policies.
    let configured_updates = ctx.repo.config.boolean("rebase.updaterefs", false)?;
    for option in strategy_options {
        strategy.push(option)?;
    }
    let has_strategy = strategy_name.is_some() || strategy.specified();
    let requires_merge = merge_only
        || interactive
        || !exec.is_empty()
        || empty.is_some()
        || (reapply.is_some() && !keep_base)
        || has_strategy
        || (root && onto.is_none())
        || merges == Some(true)
        || update_refs == Some(true)
        || autosquash == Some(true);
    // A configured backend is only a fallback. In particular -X implies a merge strategy.
    if !apply && patch.is_empty() && !requires_merge && trailers.is_empty() && !ignore_whitespace {
        apply = match ctx.repo.config.get("rebase.backend") {
            None | Some(b"merge") => false,
            Some(b"apply") => true,
            Some(_) => return Err(Error::invalid("unknown rebase backend")),
        };
    }
    if apply || !patch.is_empty() {
        if apply && has_strategy {
            return Err(Error::invalid("--strategy requires the merge backend"));
        }
        if requires_merge {
            return Err(Error::invalid("apply options and merge options cannot be used together"));
        }
        if merges.is_none() && configured_merges {
            return Err(Error::invalid(
                "apply options are incompatible with rebase.rebaseMerges.  Consider adding --no-rebase-merges",
            ));
        }
        if update_refs.is_none() && configured_updates {
            return Err(Error::invalid(
                "apply options are incompatible with rebase.updateRefs.  Consider adding --no-update-refs",
            ));
        }
        apply = true;
        if ignore_whitespace {
            patch.push("--ignore-whitespace".into());
        }
        crate::apply::validate_mail_options(ctx, &patch)?;
    }
    let merges = merges.unwrap_or(configured_merges);
    let update_refs = update_refs.unwrap_or(configured_updates);
    if let Some(name) = strategy_name {
        strategy.select(name)?;
    }
    if !trailers.is_empty() {
        if apply {
            return Err(Error::invalid("--trailer requires the merge backend"));
        }
        crate::mail::check_commit_trailers(&ctx.repo.config)?;
    }
    if ignore_whitespace && !apply {
        strategy.push(b"ignore-space-change")?;
    }
    if rerere_auto == Some(true) {
        crate::working::check_write_config(ctx)?;
    }
    if apply && reschedule == Some(true) {
        return Err(Error::invalid("--reschedule-failed-exec requires the merge backend"));
    }
    if apply && reapply == Some(true) {
        return Err(Error::unsupported("apply backend rebase"));
    }
    if root {
        if other.is_some() {
            return Ok(usage::invalid(warn));
        }
        other = upstream.take();
    }
    if other.is_some() && update_refs {
        return Err(Error::unsupported("combined rebase branch options"));
    }
    // An editor may turn any pick into a reword or squash. Check the
    // commit template before opening the journal or running that editor.
    if interactive || autosquash == Some(true) {
        continue_pick::check_todo(ctx)?;
    }
    if !warn && let Some(message) = invalid_exec(&exec) {
        return Err(Error::invalid(message));
    }
    if autostash {
        crate::pull::autostash::check(ctx)?;
    }
    let fork_point = fork_point
        .unwrap_or(!root && !keep_base && upstream.is_none() && ctx.repo.config.boolean("rebase.forkpoint", true)?);
    if root && fork_point {
        return Err(Error::invalid("options '--root' and '--fork-point' cannot be used together"));
    }
    if keep_base && (onto.is_some() || root) {
        return Err(Error::invalid("incompatible rebase base options"));
    }
    if upstream == Some(b"") {
        return Err(Error::invalid("invalid upstream ''"));
    }
    let upstream = match upstream {
        Some(b"-") => b"@{-1}".as_slice(),
        _ => upstream.unwrap_or_default(),
    };
    Ok(Some(Request {
        strategy,
        checkout_hook: has_hook(ctx, "post-checkout")?,
        detach_first: false,
        // Like a commit hook, a signer can stop between picks.
        commit_hook: signing.is_some() || has_hook(ctx, "post-commit")? || has_hook(ctx, "prepare-commit-msg")?,
        root,
        apply,
        patch,
        rerere_auto,
        keep_base,
        fork_point,
        no_verify,
        interactive,
        autostash,
        update_refs,
        merges,
        discard_empty,
        redundant: empty.unwrap_or(if interactive {
            Redundant::Stop
        } else if exec.is_empty() {
            Redundant::Drop
        } else {
            Redundant::Keep
        }),
        autosquash: autosquash.unwrap_or(interactive && ctx.repo.config.boolean("rebase.autosquash", false)?),
        exec,
        upstream,
        other,
        onto: onto.unwrap_or(upstream),
        action: b"rebase",
        signoff,
        signing,
        reschedule: reschedule.unwrap_or(ctx.repo.config.boolean("rebase.reschedulefailedexec", false)?),
        author_date,
        ignore_date,
        cousins,
        quiet,
        stat,
        verbose: verbose.then(|| crate::diff_tree::LogDiff::parse(ctx, &["--stat".into()])).transpose()?,
        reapply: reapply.unwrap_or(keep_base),
        force: force || signoff || author_date || ignore_date || !trailers.is_empty(),
        trailers,
    }))
}

mod apply;
mod continue_pick;
mod control;
mod edit;
mod equivalent;
mod fold;
mod journal;
mod missing;
mod rollback;
mod topology;
mod updates;
mod usage;
mod validate;
use journal::{Journal, Pause};

enum Outcome<H: HashKind> {
    FastForward,
    Commit(Id<H>, Vec<u8>),
    Drop,
    Empty(Pause),
    Conflict(Pause, Option<Box<fold::Messages>>),
}
struct Pick<H: HashKind> {
    source: Id<H>,
    plan: plan::Prepared<H>,
    mode: fold::Mode,
    commit: Outcome<H>,
}
struct Original<'a, H: HashKind> {
    // HEAD can be on a different branch when the user names a second
    // argument. Only the selected branch's old tip belongs in ORIG_HEAD.
    original: Id<H>,
    previous_orig: Option<Id<H>>,
    draft: Option<Stamp>,
    checkout: Ready<H>,
    checkout_name: &'a [u8],
    saved: Option<Receipt<H>>,
    branch: &'a [u8],
    updates: updates::Updates<H>,
    labels: topology::Labels<H>,
    notes: crate::notes::rewrite::Rewrite,
}
struct Chain<H: HashKind> {
    sentinel: Option<Id<H>>,
    resets: std::collections::BTreeMap<Vec<u8>, Id<H>>,
    pending: fori_diff::merge::Plan<H>,
    picks: Vec<Pick<H>>,
    start: Ready<H>,
    end: Ready<H>,
}
fn identity(raw: &[u8]) -> Result<(&[u8], &[u8])> {
    let end = raw.iter().rposition(|b| *b == b'>').ok_or_else(|| Error::corrupt("invalid rebase identity"))?;
    raw.split_at_checked(end.saturating_add(1)).ok_or_else(|| Error::corrupt("invalid identity length"))
}
fn merge_hook<H: HashKind>(ctx: &mut Context<'_>, draft: Option<&Message>, body: &[u8]) -> Result<HookOutcome> {
    let commit = Commit::<H>::parse(body)?;
    let author = commit.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("missing author"))?;
    let old = ctx.author_env.replace(crate::commit::author_environment(author)?);
    let outcome = match draft {
        Some(draft) => draft.prepare(ctx),
        None => ctx.hook(Hook::PostCommit),
    };
    ctx.author_env = old;
    outcome
}

fn reset_date(author: &[u8]) -> Result<Vec<u8>> {
    Ok([identity(author)?.0, b" ", fori_repo::parse_date("")?.as_bytes()].concat())
}

fn write_commit<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    tree: Id<H>,
    parents: &[Id<H>],
    author: &[u8],
    text: &[u8],
    fold_source: Option<Id<H>>,
) -> Result<Option<Id<H>>> {
    // An edited fold keeps the base author but Git dates its committer from the final row's author script.
    let mut raw = Vec::new();
    let date = if let Some(source) = fold_source.filter(|_| machine.opts.author_date && !machine.opts.ignore_date) {
        machine.objects.read(&source, &mut raw)?;
        let commit = Commit::<H>::parse(&raw)?;
        Some(commit.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("missing fold author"))?)
    } else {
        None
    };
    let mut body = encode_commit(&machine.opts, tree, parents, author, &ctx.repo.config.committer()?, text, date)?;
    if let Some(key) = machine.opts.signing.as_deref()
        && !record::signed::<H>(ctx, &mut body, key, true)?
    {
        return Ok(None);
    }
    machine.objects.write(ObjectKind::Commit, &body).map(Some)
}

fn encode_commit<H: HashKind>(
    opts: &Options,
    tree: Id<H>,
    parents: &[Id<H>],
    author: &[u8],
    committer: &[u8],
    text: &[u8],
    date_source: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let reset;
    let author = if opts.ignore_date {
        reset = reset_date(author)?;
        &reset
    } else {
        author
    };
    let dated;
    let actor = if opts.author_date {
        dated = [identity(committer)?.0, identity(date_source.unwrap_or(author))?.1].concat();
        dated.as_slice()
    } else {
        committer
    };
    Ok(record::encode(tree, parents, author, actor, text))
}

// Hooks and conflict journals consume the raw draft. Only the commit body is cleaned.
fn direct_text<'a>(ctx: &Context<'_>, opts: &Options, raw: &'a [u8]) -> Result<std::borrow::Cow<'a, [u8]>> {
    let cleanup = opts.direct_cleanup();
    if opts.mail || cleanup == Cleanup::Verbatim {
        return Ok(raw.into());
    }
    let mut text = Vec::new();
    let prefix = crate::config::editor::comment(ctx)?;
    crate::config::editor::strip(raw, (cleanup == Cleanup::Strip).then_some(prefix), &mut text);
    Ok(text.into())
}

fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    request: &Request<'_>,
    start: Ready<H>,
    mut pending: fori_diff::merge::Plan<H>,
    program: (&[fold::Step<H>], &Journal, Option<Id<H>>),
    basis: Ready<H>,
) -> Result<Chain<H>> {
    let (ids, journal, sentinel) = program;
    if ids.iter().any(|s| s.mode.edits_fold() || s.mode == fold::Mode::Reword) || journal.edits_merge() {
        continue_pick::check_todo(ctx)?;
    }
    let mut slots = Vec::new();
    let topology::Graph { links, resets, end } =
        topology::links(ctx, journal, machine.refs, machine.objects, &start, &mut slots, sentinel)?;
    let fork_tree = |id, buf: &mut Vec<u8>| {
        if sentinel == Some(id) { hash_object(ObjectKind::Tree, b"") } else { revision::tree(machine.objects, id, buf) }
    };
    let fork = |key: &[u8]| match resets.get(key) {
        Some(&id) => Ok(id),
        None => ranges::commit(ctx, machine.objects, key),
    };
    let slot = |slots: &[Option<Ready<H>>], pos: usize| {
        slots
            .get(pos)
            .and_then(Option::as_ref)
            .map(|s| (s.tip, s.tree))
            .ok_or_else(|| Error::corrupt("missing label tip"))
    };
    let attr_index = fori_index::Image::empty();
    let mut integrate = merge::replay_with_children(&ctx.repo, machine.objects, &attr_index, basis.tree, Some(ctx))?;
    // A private pick adds no stored ancestors. A direct join adds its side tip.
    let mut parents = Vec::new();
    if matches!(links.last().and_then(|l| l.merge.as_ref()), Some(topology::Join::Revision(_))) {
        let ancestor = if start.tip.is_null() { basis.tip } else { start.tip };
        if ancestor.is_null() {
            return Err(Error::unsupported("direct rebase merge after a root amendment"));
        }
        parents.push(ancestor);
    }
    let mut scratch = Vec::new();
    let mut picks = Vec::new();
    let mut tree = start.tree;
    let mut tip = start.tip;
    // Fast-forwards and no-ops do not create a commit or require an identity.
    let cached = std::cell::OnceCell::<Vec<u8>>::new();
    let committer = || -> Result<&[u8]> {
        if let Some(ident) = cached.get() {
            return Ok(ident);
        }
        let ident = ctx.repo.config.committer()?;
        Ok(cached.get_or_init(|| ident))
    };
    let mut dynamic = false;
    for (pos, &fold::Step { id: source, mode }) in ids.iter().enumerate() {
        let link = links.get(pos);
        if let Some(link) = link {
            // Once a planned id is already stored, it subsumes the entire private prefix.
            if !parents.is_empty() && pos != 0 && machine.objects.stored(&tip)? {
                parents.clear();
                parents.push(tip);
            }
            if pos != 0 {
                slots.push(Some(Ready { tip, tree }));
            }
            if let Some(key) = link.external {
                tip = fork(key)?;
                tree = fork_tree(tip, &mut scratch)?;
            } else {
                (tip, tree) = slot(&slots, link.parent)?;
            }
        }
        let folding = !matches!(mode, fold::Mode::Pick | fold::Mode::Reword | fold::Mode::Merge);
        if machine.objects.read(&source, &mut scratch)? != ObjectKind::Commit {
            return Err(Error::invalid("expected commit"));
        }
        let original = Commit::<H>::parse(&scratch)?;
        let author =
            original.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("missing author"))?;
        if original.headers().any(|h| h.value(b"encoding").is_some()) {
            return Err(Error::unsupported("rebase commit encoding"));
        }
        if mode == fold::Mode::Merge {
            let target = link.and_then(|l| l.merge.as_ref()).ok_or_else(|| Error::invalid("missing merge target"))?;
            let (base_tree, parent, side) = match target {
                topology::Join::Slots { base, other } => {
                    let (_, base_tree) = slot(&slots, *base)?;
                    let (parent, side) = slot(&slots, *other)?;
                    (base_tree, parent, side)
                }
                topology::Join::Revision(name) => {
                    let parent = ranges::commit(ctx, machine.objects, name)?;
                    // Bound the width of hypothetical merges, not the length of a stored spine.
                    if parents.len() > 64 {
                        return Err(Error::unsupported("more than 64 private rebase joins"));
                    }
                    let bases = ranges::history(ctx, machine.objects)?.merge_bases(parent, &parents)?;
                    let [base] = bases.as_slice() else {
                        return Err(Error::unsupported("non-unique rebase merge base"));
                    };
                    if *base == parent {
                        return Err(Error::unsupported("redundant rebase merge"));
                    }
                    parents.push(parent);
                    let tree = |id| revision::tree(machine.objects, id, &mut Vec::new());
                    (tree(*base)?, parent, tree(parent)?)
                }
                topology::Join::Cousin { fork: key, other } => {
                    let base = fork(key)?;
                    // Later joins can have a private first parent. The stored
                    // root of the replay is the ancestry witness for each fork.
                    let (root, _) = slot(&slots, 0)?;
                    if base != root && !ranges::history(ctx, machine.objects)?.is_ancestor(base, root)? {
                        return Err(Error::unsupported("unrelated rebase fork"));
                    }
                    let (parent, side) = slot(&slots, *other)?;
                    (fork_tree(base, &mut Vec::new())?, parent, side)
                }
            };
            let merged = integrate([base_tree, tree, side], &machine.strategy, &pending)?;
            if !merged.plan.clean() {
                if request.strategy.has_options() {
                    return Err(Error::unsupported("conflicting rebase merge with strategy options"));
                }
                // A signer or hook can still replace the planned parents. Merge the real ones when their turn comes.
                let empty = fori_diff::merge::Merged { root: tree, plan: Default::default() };
                let text = original.message().to_vec();
                let step = plan::Prepared::collect(empty, tree, Vec::new(), Vec::new(), Vec::new(), text, &mut pending);
                let pause = Pause::prepare(ctx, machine.objects, &scratch, tree, original.tree, machine.minimum)?;
                picks.push(Pick { source, mode, plan: step, commit: Outcome::Conflict(pause, None) });
                break;
            }
            let step = plan::Prepared::collect(
                merged,
                base_tree,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                original.message().to_vec(),
                &mut pending,
            );
            merge::preflight::target(ctx, machine.objects, tree, step.merged.root, Some(&pending))?;
            tree = step.merged.root;
            if !request.force && tree == original.tree && original.parents().eq([tip, parent]) {
                tip = source;
                picks.push(Pick { source, mode, plan: step, commit: Outcome::FastForward });
                continue;
            }
            let body = encode_commit(&machine.opts, tree, &[tip, parent], author, committer()?, &step.text, None)?;
            tip = hash_object(ObjectKind::Commit, &body)?;
            picks.push(Pick { source, mode, plan: step, commit: Outcome::Commit(tip, body) });
            continue;
        }
        let hex = source.hex();
        let short = revision::abbreviated(machine.objects, source, &hex, machine.minimum)?;
        let mut step = plan::for_commit(
            ctx,
            machine,
            machine.objects,
            tree,
            (source, &original, short),
            &mut pending,
            &mut integrate,
        )?;
        if (!folding || matches!(mode, fold::Mode::Replace | fold::Mode::EditFixup)) && !request.trailers.is_empty() {
            crate::mail::commit_trailers(&ctx.repo.config, &request.trailers, &mut step.text)?;
        }
        if !step.merged.plan.clean() {
            let pause = Pause::prepare(ctx, machine.objects, &scratch, step.base, original.tree, machine.minimum)?;
            if folding && picks.is_empty() && journal.completed == 0 {
                return Err(Error::invalid("cannot fixup without a previous commit"));
            }
            picks.push(Pick { source, mode, plan: step, commit: Outcome::Conflict(pause, None) });
            break;
        }
        // The synthetic empty commit is a checkout target, never an
        // ancestor of the rewritten history. A reordered original root
        // after that first pick is an ordinary patch, not a fast-forward.
        let new_root = sentinel == Some(tip);
        let redundant = step.merged.root == tree && original.tree != step.base;
        let commit = if folding && redundant && request.redundant == Redundant::Drop {
            Outcome::Drop
        } else if folding {
            tree = step.merged.root;
            let body =
                fold::amend(ctx, machine, picks.last(), Ready { tip, tree }, mode, &mut step.text, committer()?)?;
            tip = hash_object(ObjectKind::Commit, &body)?;
            Outcome::Commit(tip, body)
        } else if !request.force
            && !request.apply
            && !dynamic
            && (original.parents().next() == Some(tip) || (new_root && original.parents().next().is_none()))
        {
            tree = original.tree;
            tip = source;
            Outcome::FastForward
        } else if redundant && request.redundant != Redundant::Keep {
            if request.redundant == Redundant::Stop {
                let pause = Pause::prepare(ctx, machine.objects, &scratch, step.base, original.tree, machine.minimum)?;
                picks.push(Pick { source, mode, plan: step, commit: Outcome::Empty(pause) });
                break;
            }
            Outcome::Drop
        } else {
            tree = step.merged.root;
            let parent = (!new_root).then_some(tip);
            let text = direct_text(ctx, &machine.opts, &step.text)?;
            let body = encode_commit(&machine.opts, tree, parent.as_slice(), author, committer()?, &text, None)?;
            tip = hash_object(ObjectKind::Commit, &body)?;
            Outcome::Commit(tip, body)
        };
        dynamic |= (mode == fold::Mode::Reword && links.is_empty()) || mode.edits_fold();
        picks.push(Pick { source, mode, plan: step, commit });
    }
    fold::combine(machine.objects, &mut picks, crate::config::editor::comment(ctx)?, &fold::signature(machine, ctx)?)?;
    // A trailing reset has no following pick to select the final checkout.
    if let Some(link) = end
        && picks.len() == ids.len()
    {
        if let Some(key) = link.external {
            tip = fork(key)?;
            tree = fork_tree(tip, &mut scratch)?;
        } else {
            (tip, tree) = slot(&slots, link.parent)?;
        }
    }
    Ok(Chain { sentinel, resets, pending, picks, start, end: Ready { tip, tree } })
}

pub(crate) fn preflight_pull(ctx: &Context<'_>, args: &[OsString]) -> Result<bool> {
    let request = parse(ctx, args, false)?.ok_or_else(|| Error::invalid("missing exec command"))?;
    check_operation(ctx, false)?;
    check_observers(ctx)?;
    crate::rerere::enabled(ctx)?;
    merge::settings(&ctx.repo.config)?;
    match ctx.repo.layout.format {
        Format::Sha1 => {
            merge::preflight::index(ctx, &stage::Snapshot::<Sha1>::read(&ctx.repo.layout.index_file)?.index)
        }
        Format::Sha256 => {
            merge::preflight::index(ctx, &stage::Snapshot::<Sha256>::read(&ctx.repo.layout.index_file)?.index)
        }
    }?;
    Ok(request.apply)
}
fn check_operation(ctx: &Context<'_>, pull: bool) -> Result<()> {
    let git = &ctx.repo.layout.git_dir;
    for name in [
        "rebase-apply",
        "rebase-merge",
        "sequencer",
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "MERGE_AUTOSTASH",
    ] {
        if pull && name == "MERGE_AUTOSTASH" {
            continue;
        }
        let file = git.join(name);
        if file.try_exists().map_err(|e| Error::io("stat", file, e))? {
            return Err(Error::unsupported("operation in progress"));
        }
    }
    Ok(())
}

fn check_observers(ctx: &Context<'_>) -> Result<()> {
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    for event in ["reference-transaction", "post-index-change"] {
        if hooks.find(event).is_some() || hooks.configured(event)?.next().is_some() {
            return Err(Error::unsupported("observed rebase"));
        }
    }
    Ok(())
}
fn tracking<H: HashKind>(
    ctx: &mut Context<'_>,
    refs: &dyn RefStore<H>,
    branch: Option<&[u8]>,
) -> Result<Option<Vec<u8>>> {
    if let Some(short) = branch
        && let Some(target) = crate::for_each_ref::tracking::branch_target(&ctx.repo.config, refs, short)?
    {
        return Ok(Some(target));
    }
    // Git builtin/rebase.c:error_on_missing_default_upstream prints on stdout.
    ctx.line(if branch.is_some() {
        b"There is no tracking information for the current branch."
    } else {
        b"You are not currently on a branch."
    })?;
    ctx.line(b"Please specify which branch you want to rebase against.\nSee git-rebase(1) for details.\n\n    git rebase '<branch>'\n")?;
    if let Some(short) = branch {
        let key = [b"branch.".as_slice(), short, b".remote"].concat();
        let remote = ctx
            .repo
            .config
            .entries()
            .rev()
            .find_map(|(_, k, v)| (k == key).then_some(v).flatten())
            .unwrap_or(b"<remote>");
        let advice = [b"If you wish to set tracking information for this branch you can do so with:\n\n    git branch --set-upstream-to=".as_slice(), remote, b"/<branch> ", short, b"\n"].concat();
        ctx.line(&advice)?;
    }
    Ok(None)
}

fn capture<H: HashKind>(
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    enabled: bool,
) -> Result<Option<crate::stash::Capture<H>>> {
    let mut captured = None;
    if enabled
        && crate::stash::create(ctx, machine.refs, false, &["autostash".into()], Some(&mut captured))?
            != ExitStatus::Success
    {
        return Err(Error::invalid("cannot create autostash"));
    }
    Ok(captured)
}

/// Autostash belongs to the current checkout, not necessarily the branch
/// selected by the second positional argument. Record it before cleaning.
fn clean_saved<H: HashKind>(
    ctx: &mut Context<'_>,
    machine: &Replay<'_, H>,
    checkout: Ready<H>,
    checkout_name: &[u8],
    image: &stage::Snapshot<H>,
    captured: crate::stash::Capture<H>,
    apply: bool,
) -> Result<Receipt<H>> {
    let id = captured.id;
    let receipt = format!("{id}\n");
    if apply {
        state::Apply::create(ctx)?;
        state::state(ctx, "rebase-apply/autostash", receipt.as_bytes())?;
    } else {
        state::RebaseDir::create_saved(ctx, receipt.as_bytes())?;
    }
    let dir = ctx.repo.layout.git_dir.join(if apply { "rebase-apply" } else { "rebase-merge" });
    let saved = Receipt::read(&dir)?.filter(|saved| saved.id == id).ok_or_else(|| changed_stash(id))?;
    let hex = id.hex();
    let short = revision::abbreviated(machine.objects, id, &hex, machine.minimum)?;
    ctx.line(&[b"Created autostash: ".as_slice(), short].concat())?;
    ctx.out.flush().map_err(crate::output_error)?;
    check_saved(ctx, apply, Some(saved))?;
    check_checkout(machine.refs, checkout_name, checkout.tip)?;
    if !image.unchanged(&ctx.repo.layout.index_file) {
        return Err(Error::invalid("repository changed while stashing"));
    }
    if !captured.discard(ctx, machine.objects, checkout.tree, &|ctx| check_saved(ctx, apply, Some(saved)))? {
        return Err(Error::invalid("could not reset --hard"));
    }
    check_saved(ctx, apply, Some(saved))?;
    Ok(saved)
}

// A hook can replace a receipt with the same bytes, or move the journal.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Receipt<H: HashKind> {
    id: Id<H>,
    file: crate::prune_packed::Stamp,
    directory: (u64, u64),
}

fn changed_stash<H: HashKind>(id: Id<H>) -> Error {
    Error::invalid(format!(
        "autostash changed during rebase; verify the original commit {id} instead of using the current receipt"
    ))
}

impl<H: HashKind> Receipt<H> {
    fn read(dir: &std::path::Path) -> Result<Option<Self>> {
        Self::load(dir, "autostash")
    }
    fn root(ctx: &Context<'_>, expected: Option<Id<H>>) -> Result<Option<Self>> {
        let receipt = Self::load(&ctx.repo.layout.git_dir.join("rebase-merge"), "squash-onto")?;
        if receipt.map(|r| r.id) != expected {
            return Err(Error::invalid("squash-onto changed during rebase; inspect the journal before recovering"));
        }
        Ok(receipt)
    }
    fn load(dir: &std::path::Path, name: &str) -> Result<Option<Self>> {
        use crate::prune_packed::Stamp;
        let path = dir.join(name);
        let Some(file) = Stamp::get(&path)? else { return Ok(None) };
        let directory = journal::identity(dir)?;
        let (bytes, meta) = crate::bounded::Budget::new(64 * 1024 * 1024).regular_file(&path)?;
        if file != Stamp::from_metadata(&meta) || !file.matches(&path) || directory != journal::identity(dir)? {
            return Err(Error::invalid(format!("{name} changed while reading the rebase journal")));
        }
        Ok(Some(Self { id: Id::parse(bytes.trim_ascii_end())?, file, directory }))
    }
}

fn check_saved<H: HashKind>(ctx: &Context<'_>, apply: bool, saved: Option<Receipt<H>>) -> Result<()> {
    let dir = ctx.repo.layout.git_dir.join(if apply { "rebase-apply" } else { "rebase-merge" });
    let current = Receipt::read(&dir).inspect_err(|_| {
        if let Some(Receipt { id, .. }) = saved {
            eprintln!("hint: Verify the original autostash {id} before restoring.");
        }
    })?;
    match (saved, current) {
        (None, None) => Ok(()),
        (Some(old), Some(now)) if old == now => super::check_locks([dir.join("autostash.lock")]),
        (Some(old), Some(now)) if apply && old.id == now.id => Err(Error::invalid(format!(
            "apply rebase state changed; verify the original autostash {} before restoring",
            old.id
        ))),
        (Some(receipt), _) => Err(changed_stash(receipt.id)),
        (None, Some(_)) => Err(Error::invalid("unexpected autostash appeared during rebase")),
    }
}

fn finish_saved<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    checkout: (&[u8], Id<H>),
    saved: Option<Receipt<H>>,
    apply: bool,
) -> Result<()> {
    if let Some(Receipt { id, .. }) = saved {
        let stash = crate::pull::autostash::Saved::resume(ctx, id)?;
        check_saved(ctx, apply, saved)?;
        check_restore(ctx, refs, checkout.0, checkout.1)?;
        stash.apply_detached(ctx)?;
    }
    if apply || saved.is_some() {
        check_saved(ctx, apply, saved)?;
        if let Some(Receipt { id, .. }) = saved {
            state::RebaseDir::finish_saved(ctx, id, apply)?;
        } else {
            let dir = ctx.repo.layout.git_dir.join("rebase-apply");
            state::retire_rebase_with::<H>(&dir, None, || apply::Journal::opening(&dir, false).map(drop))?;
        }
    }
    Ok(())
}

fn invalid_exec(commands: &[&[u8]]) -> Option<&'static str> {
    commands.iter().find_map(|cmd| {
        if cmd.contains(&b'\n') {
            Some("exec commands cannot contain newlines")
        } else if cmd.iter().all(|c| c.is_ascii_whitespace() || *c == 0x0b) {
            Some("empty exec command")
        } else {
            None
        }
    })
}

fn reflog_action() -> std::borrow::Cow<'static, [u8]> {
    use std::borrow::Cow;
    std::env::var_os("GIT_REFLOG_ACTION").map_or(Cow::Borrowed(b"rebase"), |s| Cow::Owned(s.into_encoded_bytes()))
}

pub(crate) fn skip_mail(ctx: &mut Context<'_>) -> Result<ExitStatus> {
    let status = match ctx.repo.layout.format {
        fori_core::Format::Sha1 => control::run::<fori_core::Sha1>(ctx, b"--skip", true)?,
        fori_core::Format::Sha256 => control::run::<fori_core::Sha256>(ctx, b"--skip", true)?,
    };
    Ok(if status == ExitStatus::Failure { ExitStatus::Fatal } else { status })
}

pub(crate) fn execute<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    action: &[u8],
    deferred: Option<crate::fetch::submodules::Pending<H>>,
    upkeep: Option<crate::commit::Auto>,
) -> Result<ExitStatus> {
    crate::commit::warn_auto(ctx);
    // As Git: an am stopped inside a rebase owns the worktree, so --abort must not reset it.
    if ctx.repo.layout.git_dir.join("rebase-apply/applying").exists() {
        return Err(Error::invalid("It looks like 'git am' is in progress. Cannot rebase."));
    }
    if matches!(args, [arg] if arg == "--continue" || arg == "--skip") {
        super::record::summary_options(ctx)?;
    }
    let (status, quiet) = if let [arg] = args
        && matches!(
            arg.as_bytes(),
            b"--continue" | b"--skip" | b"--abort" | b"--quit" | b"--edit-todo" | b"--show-current-patch"
        ) {
        fori_core::trace::mode(match arg.as_bytes() {
            b"--continue" => "continue",
            b"--skip" => "skip",
            b"--abort" => "abort",
            b"--quit" => "quit",
            b"--edit-todo" => "edit_todo",
            _ => "show_current_patch",
        });
        if !matches!(arg.as_bytes(), b"--abort" | b"--continue" | b"--skip") {
            return control::run::<H>(ctx, arg.as_bytes(), false);
        }
        let dir = &ctx.repo.layout.git_dir;
        let quiet = dir.join("rebase-merge/quiet").is_file()
            || super::resume::read(&dir.join("rebase-apply"), "quiet")?.is_some_and(|s| s.trim_ascii() == b"t");
        (control::run::<H>(ctx, arg.as_bytes(), false)?, quiet)
    } else {
        let Some(mut request) = parse(ctx, args, true)? else { return Ok(ExitStatus::Usage) };
        if !action.is_empty() && request.apply != deferred.is_some() {
            return Err(Error::invalid("rebase backend changed after pull preflight"));
        }
        let quiet = request.quiet;
        let env = reflog_action();
        request.action = if action.is_empty() { &env } else { action };
        (start(ctx, request, !action.is_empty(), deferred)?, quiet)
    };
    // Edit and break are successful stops, not completed rebases.
    if status == ExitStatus::Success
        && let Some(auto) = upkeep
        && !ctx.repo.layout.git_dir.join("rebase-merge").is_dir()
        && !ctx.repo.layout.git_dir.join("rebase-apply").is_dir()
    {
        auto.notify::<H>(ctx, quiet);
    }
    Ok(status)
}

fn start<H: HashKind>(
    ctx: &mut Context<'_>,
    request: Request<'_>,
    pull: bool,
    deferred: Option<crate::fetch::submodules::Pending<H>>,
) -> Result<ExitStatus> {
    let mut request: Request<'_> = request;
    fori_core::trace::mode(if request.interactive {
        "interactive"
    } else if !request.exec.is_empty() {
        "interactive-exec"
    } else {
        "undefined"
    });
    if let Some(message) = invalid_exec(&request.exec) {
        eprintln!("error: {message}");
        return Ok(ExitStatus::Failure);
    }
    let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if !pull
        && !request.autostash
        && image.index.conflicts().next().is_some()
        && ctx.repo.layout.git_dir.join("MERGE_HEAD").exists()
    {
        crate::stage::needs_merge(ctx.out, &image.index)?;
        eprintln!(
            "error: cannot rebase: You have unstaged changes.\nerror: additionally, your index contains uncommitted changes.\nerror: Please commit or stash them."
        );
        return Ok(ExitStatus::Failure);
    }
    check_operation(ctx, pull)?;
    let refs = refs::store::<H>(ctx)?;
    let objects = match &deferred {
        Some(plan) => plan.store(ctx)?,
        None => ctx.objects::<H>()?,
    };
    let resolved = refs.resolve(RefName::new(b"HEAD")?)?;
    let current = resolved.id.ok_or_else(|| Error::invalid("cannot rebase unborn HEAD"))?;
    let checkout = (resolved.name.as_slice(), current);
    let local;
    let (before, branch) = if let Some(name) = request.other {
        local = [b"refs/heads/".as_slice(), name].concat();
        if let Ok(reference) = RefName::new(&local)
            && let Some(target) = refs.read(reference)?
        {
            let fori_refs::Target::Direct(id, _) = target else {
                return Err(Error::invalid("cannot rebase a symbolic branch"));
            };
            if local == resolved.name {
                // A forced worktree checkout can have the same branch in two places.
                crate::worktree::check_branch(ctx, &*refs, &local, false)?;
            } else if let Some((path, _)) = crate::branch::change::in_use(ctx, &*refs, &local)? {
                return Err(Error::invalid(format!(
                    "'{}' is already used by worktree at '{}'",
                    String::from_utf8_lossy(name),
                    path.display()
                )));
            }
            (id, local.as_slice())
        } else {
            (ranges::commit(ctx, &objects, name)?, b"detached HEAD".as_slice())
        }
    } else {
        (current, if resolved.name == b"HEAD" { b"detached HEAD".as_slice() } else { &resolved.name })
    };
    let short = branch.strip_prefix(b"refs/heads/").unwrap_or(b"HEAD");
    let tracked;
    let implicit = !request.root && request.upstream.is_empty();
    if implicit {
        let Some(name) = tracking(ctx, &*refs, branch.strip_prefix(b"refs/heads/"))? else {
            return Ok(ExitStatus::Failure);
        };
        tracked = name;
        if tracked.starts_with(b"refs/") && refs.resolve(RefName::new(&tracked)?)?.id.is_none() {
            return Err(Error::invalid(format!("invalid upstream '{}'", String::from_utf8_lossy(&tracked))));
        }
        request.upstream = &tracked;
        if request.onto.is_empty() {
            request.onto = &tracked;
        }
    }
    // Pull passes full IDs; the staged tip isn't visible to repository revision lookup yet.
    let resolve = |arg: &[u8]| {
        if deferred.is_some() {
            Id::<H>::from_hex(arg).ok_or_else(|| Error::invalid("invalid staged rebase target"))
        } else {
            ranges::commit(ctx, &objects, arg)
        }
    };
    let upstream = (!request.root).then(|| resolve(request.upstream)).transpose().map_err(|e| {
        if revision::is_missing(&e) || (implicit && matches!(e.reason(), fori_core::Reason::Invalid(_))) {
            Error::invalid(format!("invalid upstream '{}'", String::from_utf8_lossy(request.upstream)))
        } else {
            e
        }
    })?;
    let mut graph = ranges::history(ctx, &objects)?;
    let mut synthetic = None;
    let mut onto = if request.root && request.onto.is_empty() {
        let empty = hash_object::<H>(ObjectKind::Tree, b"")?;
        let body = record::encode(empty, &[], &ctx.repo.config.author()?, &ctx.repo.config.committer()?, b"");
        let id = hash_object(ObjectKind::Commit, &body)?;
        synthetic = Some((empty, body));
        id
    } else if let Some(pos) = request.onto.windows(3).position(|s| s == b"...") {
        let (left, rest) = request.onto.split_at_checked(pos).ok_or_else(|| Error::invalid("invalid --onto"))?;
        let right = rest.strip_prefix(b"...").ok_or_else(|| Error::invalid("invalid --onto"))?;
        let resolve = |arg: &[u8]| if arg.is_empty() { Ok(before) } else { ranges::commit(ctx, &objects, arg) };
        let bases = graph.merge_bases(resolve(left)?, &[resolve(right)?])?;
        let [base] = bases.as_slice() else { return Err(Error::invalid("need exactly one merge base")) };
        *base
    } else {
        resolve(request.onto).map_err(|e| {
            if matches!(e.reason(), fori_core::Reason::Invalid(_)) {
                Error::invalid(format!("Does not point to a valid commit '{}'", String::from_utf8_lossy(request.onto)))
            } else {
                e
            }
        })?
    };
    let notes = crate::notes::rewrite::Rewrite::prepare(ctx, &*refs, &objects, "notes.rewrite.rebase")?;
    let machine = Replay {
        objects: &objects,
        refs: &*refs,
        action: Action::Pick,
        opts: Options {
            mail: request.apply,
            cleanup: if request.apply { None } else { super::configured_cleanup(ctx) },
            patch: request.patch.clone(),
            rerere_auto: request.rerere_auto,
            signoff: request.signoff,
            signing: if request.apply {
                apply::signing(ctx, request.signing.clone())?
            } else {
                request.signing.clone()
            },
            author_date: request.author_date,
            ignore_date: request.ignore_date,
            ..Default::default()
        },
        minimum: revision::minimum(&ctx.repo.config, &objects)?,
        strategy: request.strategy.configure(merge::settings(&ctx.repo.config)?),
        rerere: crate::rerere::enabled(ctx)?,
    };
    let mut refresh = None;
    let old = if request.autostash {
        merge::preflight::index(ctx, &image.index)?;
        if image.index.conflicts().len() != 0 {
            return Err(Error::invalid("unmerged files"));
        }
        revision::tree(&objects, current, &mut Vec::new())?
    } else {
        let start = plan::start(ctx, &machine, current, &image.index)?;
        let scan = fori_work::scan(&ctx.repo, &image.index, fori_work::Untracked::No)?;
        let mut dirty = false;
        let (_, updates) =
            crate::status::refresh_after(ctx, &image, &objects, &scan, None, |_, _, _, _| dirty = true, || Ok(()))?;
        // Git's initial refresh writes only changed or racily clean entries.
        if !updates.is_empty() {
            refresh = Some(updates);
        }
        if dirty {
            eprintln!("error: cannot rebase: You have unstaged changes.");
        }
        match start {
            plan::Start::Ready(old, _) if !dirty => old,
            start => {
                if matches!(start, plan::Start::Staged) {
                    if dirty {
                        eprintln!("error: additionally, your index contains uncommitted changes.");
                    } else {
                        eprintln!("error: cannot rebase: Your index contains uncommitted changes.");
                    }
                }
                eprintln!("error: Please commit or stash them.");
                return Ok(ExitStatus::Failure);
            }
        }
    };
    let mut ids = Vec::new();
    let mut join = None;
    let mut joins = 0usize;
    // With --root --onto, upstream is absent from the hook and help text,
    // but the real destination still excludes reachable and equivalent picks.
    let range_base = upstream.or_else(|| (request.root && synthetic.is_none()).then_some(onto));
    let mut exclude: Vec<_> = range_base.into_iter().collect();
    let keep_name;
    if request.keep_base {
        let bases = graph.merge_bases(before, &exclude)?;
        let [base] = bases.as_slice() else { return Err(Error::invalid("need exactly one merge base with branch")) };
        onto = *base;
        keep_name = [request.upstream, b"...", short].concat();
        request.onto = &keep_name;
    }
    let mut restriction = None;
    if (request.fork_point || implicit) && ctx.repo.config.boolean("core.warnambiguousrefs", true)? {
        // Ordinary lookup warns but accepts the first match; fork-point needs a unique reflog.
        let mut found = false;
        for &(prefix, suffix) in revision::REF_RULES {
            let candidate = [prefix, request.upstream, suffix].concat();
            if let Some(name) = revision::ref_candidate(&candidate)
                && refs.resolve(name)?.id.is_some()
            {
                if found {
                    let name = String::from_utf8_lossy(request.upstream);
                    for arg in [request.upstream, request.onto] {
                        if arg == request.upstream {
                            eprintln!("warning: refname '{name}' is ambiguous.");
                        }
                    }
                    if request.fork_point {
                        return Err(Error::invalid(format!("Ambiguous refname: '{name}'")));
                    }
                    break;
                }
                found = true;
            }
        }
    }
    if request.fork_point {
        let reference = revision::resolve::<H>(ctx, request.upstream)?;
        let name = reference.name.ok_or_else(|| Error::invalid("expected a ref"))?;
        let name = RefName::new(&name)?;
        let mut candidates = Vec::new();
        // A tag or a newly created branch can have no reflog. The graph
        // then uses the current tip as the sole fork-point candidate.
        if refs.reflog_exists(name)? {
            let log = refs.reflog(name)?;
            for (i, entry) in log.entries().enumerate() {
                for id in (i == 0).then_some(entry.old).into_iter().chain([entry.new]) {
                    if !id.is_null() && matches!(objects.header(&id), Ok((ObjectKind::Commit, _))) {
                        candidates.push(id);
                    }
                }
            }
        }
        restriction = graph.fork_point(before, reference.id, &candidates)?;
        exclude.extend(restriction);
    }
    // Ordinary rebase drops merge commits, not the commits on their side
    // branches. Traverse the whole graph before filtering out merge rows.
    let order = fori_history::Options { order: fori_history::Order::Topo, ..Default::default() };
    let mut walk = graph.excluding(&[before], &exclude, order)?;
    let mut page = Page::default();
    while walk.read_page(Need::Bodies, 256, &mut page)? {
        for (id, raw) in page.bodies() {
            let commit = Commit::<H>::parse(raw)?;
            if commit.parents().nth(1).is_none() {
                ids.push(id);
            } else {
                join = Some(id);
                joins = joins.saturating_add(1);
            }
        }
    }
    drop(walk);
    if request.merges && request.autosquash {
        return Err(Error::unsupported("combined rebase graph options"));
    }
    // An unchanged merge graph must not move a cousin's fork onto the upstream.
    let up_to_date = ((join.is_none() && !request.merges)
        || (request.merges && !request.cousins && upstream == Some(onto) && !request.discard_empty))
        && !request.interactive
        && !request.patch.iter().any(|arg| matches!(arg.as_bytes(), b"--whitespace=fix" | b"--whitespace=strip"))
        && !request.autosquash
        && request.exec.is_empty()
        && restriction.is_none_or(|base| base == onto)
        // An explicit --onto can be the unique base even when the
        // upstream branch itself advanced after the fork.
        && match upstream {
            None => false,
            Some(_) if request.keep_base => true,
            Some(base) if base == onto => graph.is_ancestor(onto, before)?,
            Some(base) => graph.merge_bases(before, &[base])?.as_slice() == [onto],
        };
    if request.other.is_some() || request.apply || request.interactive || request.merges || !request.exec.is_empty() {
        check_observers(ctx)?;
    }
    if !request.force && up_to_date {
        let target = if let Some(name) = request.other {
            let tree = revision::tree(&objects, before, &mut Vec::new())?;
            merge::preflight::target(ctx, &objects, old, tree, None)?;
            Some((name, tree))
        } else {
            None
        };
        if let Some(fetch) = deferred {
            fetch.publish_pull(ctx)?;
        }
        let saved = capture(ctx, &machine, request.autostash)?
            .map(|id| clean_saved(ctx, &machine, Ready { tip: current, tree: old }, checkout.0, &image, id, false))
            .transpose()?;
        if saved.is_none()
            && let Some(updates) = refresh
        {
            crate::effects::index::LockedIndex::after_preflight(ctx, image)?.check(ctx, updates)?.publish(ctx)?;
        }
        if let Some((name, target)) = target {
            let reference = (branch != b"detached HEAD").then_some(branch);
            if !switch::transition_to_commit(
                ctx,
                &objects,
                Some(old),
                target,
                (switch::Operation::Switch, switch::Ignored::Overwrite),
                before,
                reference,
            )? {
                finish_saved(ctx, &*refs, checkout, saved, false)?;
                return Ok(ExitStatus::Failure);
            }
            let log = [request.action, b": checkout ", name].concat();
            move_checkout(ctx, &*refs, checkout, reference.map(RefName::new).transpose()?, before, &log)?;
            if request.checkout_hook {
                let _ = ctx.hook(Hook::PostCheckout(current.hex().as_str(), before.hex().as_str(), true))?;
                check_checkout(&*refs, branch, before)?;
            }
        }
        if !request.quiet {
            ctx.line(&[b"Current branch ".as_slice(), short, b" is up to date."].concat())?;
        }
        state::operation_head(ctx, &*refs, b"REBASE_HEAD", None)?;
        state::finish_merge(ctx, &*refs)?;
        finish_saved(ctx, &*refs, (branch, before), saved, false)?;
        return Ok(ExitStatus::Success);
    }
    let previous_orig = orig_head(&*refs)?;
    let check_orig = || check_origin(&*refs, previous_orig, before);
    // Apply detaches before starting am. With a descendant target the
    // checkout itself completes the operation, even under --force-rebase.
    if request.apply {
        if graph.is_ancestor(before, onto)? {
            ids.clear();
        }
        request.discard_empty = true;
    }
    ids.reverse();
    let graph_ids = request.merges.then(|| ids.clone());
    equivalent::filter(ctx, &machine, &request, &mut graph, before, range_base, &mut ids)?;
    let mut pending = fori_diff::merge::Plan::default();
    let sentinel = synthetic.as_ref().map(|_| onto);
    let tree = if let Some((empty, _)) = &synthetic {
        pending.trees.insert(*empty, Vec::new());
        *empty
    } else {
        revision::tree(&objects, onto, &mut Vec::new())?
    };
    let start = Ready { tip: onto, tree };
    let lines = if request.apply {
        journal::Instructions::plain(&objects)
    } else {
        journal::Instructions::new(ctx, &objects, request.merges)?
    };
    // Both interactive and unattended backups may abbreviate commands.
    if !request.apply {
        ctx.repo.config.boolean("rebase.abbreviatecommands", false)?;
    }
    let minimum = machine.minimum;
    let plan = |ctx: &Context<'_>,
                machine: &Replay<'_, H>,
                request: &Request<'_>,
                graph: &mut fori_history::History<'_, H>,
                updates: &mut updates::Updates<H>|
     -> Result<_> {
        let Some(graph_ids) = graph_ids.as_ref() else {
            let steps = fold::order(&objects, &ids, request.autosquash)?;
            let branches = if request.update_refs {
                let branches = updates::branches(ctx, &*refs, &ids, branch, request.interactive, updates)?;
                if request.autosquash { updates::reorder(&ids, &steps, branches) } else { branches }
            } else {
                Default::default()
            };
            let journal = Journal::plan(&lines, &steps, (upstream, before), onto, minimum, &request.exec, &branches)?;
            return Ok((journal, steps));
        };
        let text = if graph_ids.is_empty() && join.is_none() {
            // With no original tip to walk Git emits the initial label only.
            // A nonempty range filtered down to zero still has a reset.
            b"label onto\n".to_vec()
        } else if joins > 1 {
            match topology::branches(machine, (graph_ids, &ids), (before, range_base), joins, request, graph, &lines) {
                Err(e)
                    if !request.force
                        && !request.cousins
                        && upstream == Some(onto)
                        && graph_ids == &ids
                        && matches!(e.reason(), fori_core::Reason::Unsupported(_)) =>
                {
                    topology::spine(&lines, before, onto, joins)?
                }
                result => result?,
            }
        } else {
            topology::generate(
                machine,
                graph_ids,
                &ids,
                before,
                join,
                (range_base.filter(|id| *id == onto && !request.cousins), request),
                &lines,
            )?
        };
        let (journal, steps, _) = Journal::resume::<H>(Vec::new(), &text)?;
        let branches = if request.update_refs {
            // The range's ordinary picks exclude merges; the emitted program includes both.
            let targets: Vec<_> = steps.iter().map(|step| step.id).collect();
            updates::branches(ctx, &*refs, &targets, branch, true, updates)?
        } else {
            Default::default()
        };
        let journal = journal.graph(&steps, &request.exec, &branches)?;
        Ok((journal.help(&objects, (upstream, before), onto, minimum)?, steps))
    };
    let mut updates = updates::Updates::new();
    let (mut journal, steps) = plan(ctx, &machine, &request, &mut graph, &mut updates)?;
    let inputs = match steps.as_slice() {
        [step] if !pull && !request.apply && !request.merges && synthetic.is_none() => {
            super::promised::Inputs::prepare(ctx, &machine, tree, step.id)?
        }
        _ => None,
    };
    let mut machine = machine;
    if let Some(inputs) = &inputs {
        machine.objects = &inputs.objects;
    }
    let disk = || Ready { tip: current, tree: old };
    let mut chain = prepare(ctx, &machine, &request, start, pending, (&steps, &journal, sentinel), disk())?;
    let transaction = has_hook(ctx, "reference-transaction")?;
    if (transaction || has_hook(ctx, "post-index-change")?)
        && chain.picks.iter().any(|p| p.mode != fold::Mode::Pick || !matches!(p.commit, Outcome::Commit(..)))
    {
        return Err(Error::unsupported("observed non-linear rebase pick"));
    }
    if deferred.is_some() && chain.picks.len() != ids.len() {
        return Err(Error::unsupported("apply pull with an unvalidated conflict tail"));
    }
    let mails = if request.apply && !ids.is_empty() {
        Some(apply::Series::prepare(ctx, &machine, &chain, &ids, &request)?)
    } else {
        None
    };
    let Some(detach_first) = merge::preflight::detach(ctx, &objects, old, chain.start.tree, &chain.pending)? else {
        return Ok(ExitStatus::Failure);
    };
    request.detach_first = detach_first;
    merge::preflight::target(ctx, &objects, old, chain.end.tree, Some(&chain.pending))?;
    let mut statistics = Vec::new();
    if request.stat && synthetic.is_some() {
        if request.verbose.is_some() {
            statistics.extend_from_slice(format!("Changes to {onto}:\n").as_bytes());
        }
    } else if request.stat {
        let bases = graph.merge_bases(before, &[onto])?;
        let base = if let [id] = bases.as_slice() { Some(*id) } else { None };
        if request.verbose.is_some() {
            if let Some(base) = base {
                statistics.extend_from_slice(format!("Changes from {base} to {onto}:\n").as_bytes());
            } else {
                statistics.extend_from_slice(format!("Changes to {onto}:\n").as_bytes());
            }
        }
        let old = base.map(|id| revision::tree(&objects, id, &mut Vec::new())).transpose()?;
        crate::diff_tree::LogDiff::parse(ctx, &["--stat".into(), "--find-renames".into()])?
            .with_merge_summary()
            .render(&objects, machine.minimum, old, tree, &mut statistics)?;
    }
    if (request.apply || request.keep_base) && request.force && up_to_date && !request.quiet {
        if branch == b"detached HEAD" {
            ctx.line(b"HEAD is up to date, rebase forced.")?;
        } else {
            ctx.line(&[b"Current branch ".as_slice(), short, b" is up to date, rebase forced."].concat())?;
        }
    }
    if request.apply {
        let path = ctx.repo.layout.git_dir.join("rebased-patches");
        match path.symlink_metadata() {
            Ok(meta) if !meta.is_file() => return Err(Error::invalid("invalid rebased-patches file")),
            Ok(_) => rustix::fs::access(&path, rustix::fs::Access::WRITE_OK)
                .map_err(|e| Error::io("open for writing", path, e.into()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("stat", path, e)),
        }
    }
    // Refresh, pre-rebase and detach can all run hooks before the first pick.
    let draft = if request.apply { None } else { chain.capture_draft(ctx, &request)? };
    let _apply_lock = mails.as_ref().map(|_| state::Apply::lock(ctx)).transpose()?;
    let prior_mail = if mails.is_some() { apply::active_mail(&*refs)? } else { None };
    // Keep the validated chain and mails, but install their objects in the real repository.
    let installed;
    if let Some(fetch) = deferred {
        fetch.publish_pull(ctx)?;
        installed = ctx.objects::<H>()?;
        machine.objects = &installed;
    }
    // Capture can reject an unsupported index. Do this before creating
    // rebase-merge so that a refusal never leaves a live journal.
    let captured = capture(ctx, &machine, request.autostash)?;
    let fetched;
    if let Some(inputs) = &inputs {
        fetched = inputs.install(ctx, &objects)?;
        machine.objects = &fetched;
    }
    // The pre-rebase hook sees the clean checkout and only the stash receipt.
    let captured = captured
        .map(|id| {
            clean_saved(ctx, &machine, Ready { tip: current, tree: old }, checkout.0, &image, id, mails.is_some())
        })
        .transpose()?;
    if captured.is_none()
        && let Some(updates) = refresh
    {
        crate::effects::index::LockedIndex::after_preflight(ctx, image)?.check(ctx, updates)?.publish(ctx)?;
    }
    let hook_arg = if request.root { b"--root".as_slice() } else { request.upstream };
    if !request.no_verify {
        let result = ctx.hook(Hook::PreRebase(
            std::ffi::OsStr::from_bytes(hook_arg),
            request.other.map(std::ffi::OsStr::from_bytes),
        ));
        if matches!(result, Ok(HookOutcome::Veto) | Err(_)) {
            if matches!(result, Ok(HookOutcome::Veto)) {
                eprintln!("error: The pre-rebase hook refused to rebase.");
            }
            if captured.is_some() {
                finish_saved(ctx, &*refs, checkout, captured, mails.is_some())?;
            }
            result?;
            return Ok(ExitStatus::Failure);
        }
        if matches!(result, Ok(HookOutcome::Passed)) {
            check_saved(ctx, mails.is_some(), captured)?;
            check_checkout(&*refs, checkout.0, current)?;
            check_orig()?;
            // Git selects branch decorations after pre-rebase, but before the sequence editor.
            if request.update_refs {
                updates = updates::Updates::new();
                let (next, order) = plan(ctx, &machine, &request, &mut graph, &mut updates)?;
                if order != steps {
                    return Err(Error::invalid("rebase plan changed during pre-rebase hook"));
                }
                journal = next;
            }
        }
    }
    ctx.out.write_all(&statistics).map_err(crate::output_error)?;
    if mails.is_some() && captured.is_none() {
        state::Apply::create(ctx)?;
    } else if !request.apply && (request.interactive || request.autostash) {
        journal.open(ctx, branch, before, onto, &request, captured.is_some())?;
    }
    if request.apply {
        let dir = ctx.repo.layout.git_dir.join("rebase-apply");
        let mails = mails
            .map(|series| apply::Journal::opening(&dir, captured.is_some()).map(|journal| (series, journal)))
            .transpose()?;
        if !request.quiet {
            ctx.line(b"First, rewinding head to replay your work on top of it...")?;
        }
        if !switch::transition(
            ctx,
            machine.objects,
            Some(old),
            tree,
            (switch::Operation::Switch, switch::Ignored::Overwrite),
            true,
        )? {
            eprintln!("error: Could not detach HEAD");
            finish_saved(ctx, &*refs, checkout, captured, mails.is_some())?;
            return Ok(ExitStatus::Failure);
        }
        if let Some((_, journal)) = &mails {
            journal.verify()?;
            if apply::active_mail(&*refs)? != prior_mail {
                return Err(Error::invalid("REBASE_HEAD changed during rebase"));
            }
        }
        detach(ctx, &*refs, &request, (previous_orig, before), checkout, onto, onto)?;
        if let Some(mails) = mails {
            if let Some(id) = prior_mail {
                // Starting am retires a stale operation ref. Do not retire a hook's replacement.
                let edit = Edit {
                    name: RefName::new(b"REBASE_HEAD")?,
                    expected: Expected::Direct(id),
                    change: Change::Delete,
                    follow: Follow::NoDeref,
                    message: b"",
                };
                refs::publish_with(ctx, &*refs, &[edit], false, || {
                    if apply::active_mail(&*refs)? == Some(id) {
                        Ok(())
                    } else {
                        Err(Error::invalid("REBASE_HEAD changed during rebase"))
                    }
                })?;
            }
            let session = apply::Session {
                dir: &dir,
                branch,
                original: before,
                onto,
                before: Ready { tip: onto, tree },
                saved: captured,
                am_only: false,
            };
            return session.start(ctx, &machine, request.action, mails, chain, notes);
        }
        ctx.line(&[b"Fast-forwarded ".as_slice(), short, b" to ", request.onto, b"."].concat())?;
        finish_branch(ctx, &*refs, request.action, branch, before, onto, onto)?;
        state::operation_head(ctx, &*refs, b"REBASE_HEAD", None)?;
        state::finish_merge(ctx, &*refs)?;
        finish_saved(ctx, &*refs, (branch, onto), captured, false)?;
        return Ok(ExitStatus::Success);
    }
    let labels = topology::Labels::new();
    if request.interactive {
        updates.save(ctx)?;
        let checkpoint = Receipt::root(ctx, sentinel)?;
        let edited = (|| -> Result<_> {
            let (next, order) = match journal.edit(ctx, &objects, machine.minimum, onto)? {
                edit::Edited::Ready(pair) => pair,
                edit::Edited::Cancelled => return Ok(edit::Edited::Cancelled),
                edit::Edited::Repair => return Ok(edit::Edited::Repair),
            };
            if order != steps || next.has_labels() || journal.has_labels() {
                let mut pending = fori_diff::merge::Plan::default();
                if let Some((empty, _)) = &synthetic {
                    pending.trees.insert(*empty, Vec::new());
                }
                chain = prepare(
                    ctx,
                    &machine,
                    &request,
                    Ready { tip: onto, tree },
                    pending,
                    (&order, &next, sentinel),
                    disk(),
                )?;
                merge::preflight::target(ctx, &objects, old, chain.end.tree, Some(&chain.pending))?;
            }
            Ok(edit::Edited::Ready(next))
        })();
        check_saved(ctx, false, captured)?;
        check_checkout(&*refs, checkout.0, current)?;
        check_orig()?;
        if Receipt::root(ctx, sentinel)? != checkpoint {
            return Err(Error::invalid(
                "squash-onto changed during rebase editor; inspect the journal before recovering",
            ));
        }
        labels.check_cleanup(ctx, "rebase editor")?;
        updates.check(ctx)?;
        if matches!(&edited, Ok(edit::Edited::Cancelled) | Err(_))
            && let Some(Receipt { id, .. }) = captured
        {
            // Restore against the current index, preserving an editor's
            // conflicting edits. If publication itself fails, keep the
            // journal (including the autostash id) for recovery.
            check_restore(ctx, &*refs, checkout.0, current)?;
            crate::pull::autostash::Saved::resume(ctx, id)
                .and_then(|saved| saved.apply_detached(ctx))
                .map_err(|err| Error::invalid(format!("cannot restore autostash after editor failure: {err}")))?;
            check_saved(ctx, false, captured)?;
            labels.check_cleanup(ctx, "autostash restore")?;
        }
        journal = match edited {
            Ok(edit::Edited::Ready(next)) => next,
            Ok(edit::Edited::Repair) => {
                if let Some((_, body)) = &synthetic
                    && objects.write(ObjectKind::Commit, body)? != onto
                {
                    return Err(Error::corrupt("root rebase id mismatch"));
                }
                if switch::transition(
                    ctx,
                    &objects,
                    Some(old),
                    tree,
                    (switch::Operation::Switch, switch::Ignored::Overwrite),
                    true,
                )? {
                    detach(ctx, &*refs, &request, (previous_orig, before), checkout, onto, onto)?;
                }
                return Ok(ExitStatus::Failure);
            }
            Ok(edit::Edited::Cancelled) => {
                journal.finish(ctx, captured)?;
                return Ok(ExitStatus::Failure);
            }
            Err(err) => {
                journal.finish(ctx, captured)?;
                return Err(if matches!(err.reason(), fori_core::Reason::Unsupported(_)) {
                    Error::invalid(format!("cannot execute edited todo: {err}"))
                } else {
                    err
                });
            }
        };
    }
    updates.prepare(ctx, &*refs, &journal, &[])?;
    // The empty root checkout can succeed even if a file blocking the
    // first pick is absent again from the final tree.
    if synthetic.is_some()
        && let Some(first) = chain.picks.first()
    {
        let Some(detach_first) = merge::preflight::detach(ctx, &objects, old, first.plan.merged.root, &chain.pending)?
        else {
            return Ok(ExitStatus::Failure);
        };
        request.detach_first |= detach_first;
    }
    if let Some((_, body)) = synthetic
        && objects.write(ObjectKind::Commit, &body)? != onto
    {
        return Err(Error::corrupt("root rebase id mismatch"));
    }
    let original = Original {
        notes,
        original: before,
        previous_orig,
        draft,
        checkout: Ready { tip: current, tree: old },
        checkout_name: checkout.0,
        saved: captured,
        branch,
        updates,
        labels,
    };
    chain.publish(ctx, &machine, &request, original, journal, None)
}

// An observer can switch branches without changing the commit. Compare both before
// publishing the replay, returning to the branch, or restoring a saved worktree.
fn check_checkout<H: HashKind>(refs: &dyn RefStore<H>, name: &[u8], tip: Id<H>) -> Result<()> {
    let current = refs.resolve(RefName::new(b"HEAD")?)?;
    let expected = if name == b"detached HEAD" { b"HEAD".as_slice() } else { name };
    if current.name != expected || current.id != Some(tip) {
        return Err(Error::invalid("HEAD changed during rebase; inspect the checkout before recovering"));
    }
    Ok(())
}

fn check_restore<H: HashKind>(ctx: &Context<'_>, refs: &dyn RefStore<H>, branch: &[u8], tip: Id<H>) -> Result<()> {
    check_checkout(refs, branch, tip)?;
    super::check_reset_locks(ctx, branch).map_err(|error| {
        // Generic lock advice could suggest repeating an already published command.
        Error::invalid(format!("verify the checkout before restoring the autostash: {error}"))
    })
}

fn finish_log<H: HashKind>(action: &[u8], branch: &[u8], onto: Id<H>) -> Vec<u8> {
    [action, b" (finish): ", branch, b" onto ", onto.hex().as_bytes()].concat()
}

fn finish_branch<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    action: &[u8],
    branch: &[u8],
    original: Id<H>,
    onto: Id<H>,
    head: Id<H>,
) -> Result<()> {
    if branch == b"detached HEAD" {
        return check_checkout(refs, branch, head);
    }
    // The verified single-pick recovery can skip a failed detach without moving HEAD.
    let attached = head == original && refs.resolve(RefName::new(b"HEAD")?)?.name == branch;
    let previous = if attached { branch } else { b"HEAD" };
    check_checkout(refs, previous, head)?;
    // Keep Git's two ref transactions and their distinct reflogs, but don't start
    // the first one when returning to the branch is already blocked.
    if ctx.repo.layout.ref_storage == fori_repo::RefStorage::Files {
        super::check_locks([ctx.repo.layout.git_dir.join("HEAD.lock")])?;
    }
    let log = finish_log(action, branch, onto);
    update_direct(ctx, refs, (previous, head), branch, Some(original), head, &log)?;
    let log = [action, b" (finish): returning to ", branch].concat();
    let target = RefName::new(branch)?;
    move_checkout(ctx, refs, (previous, head), Some(target), head, &log)
        .inspect_err(|_| {
            eprintln!(
                "hint: Rebase updated {} to {head}. Verify HEAD and the branch before using 'git rebase --quit'; do not replay the commits.",
                String::from_utf8_lossy(branch)
            );
        })
}

fn detach_advice<H: HashKind>(head: &fori_refs::Resolved<H>, initial: Id<H>, todo: bool) -> Option<&'static str> {
    (todo && head.name == b"HEAD" && head.id == Some(initial))
        .then_some("hint: HEAD is detached. Run 'git rebase --continue' to resume or 'git rebase --abort' to cancel.")
}

#[test]
fn failed_detach_advises_only_for_recoverable_head() -> Result<()> {
    let initial = hash_object::<Sha1>(ObjectKind::Commit, b"onto")?;
    let mut head = fori_refs::Resolved { name: b"HEAD".to_vec(), id: Some(initial), peel: fori_refs::Peel::Unknown };
    let hint = detach_advice(&head, initial, true).ok_or_else(|| Error::invalid("missing detach guidance"))?;
    assert!(hint.contains("git rebase --continue") && hint.contains("git rebase --abort"));
    assert!(detach_advice(&head, initial, false).is_none());
    assert!(detach_advice(&head, Id::null(), true).is_none());
    head.name = b"refs/heads/main".to_vec();
    assert!(detach_advice(&head, initial, true).is_none());
    Ok(())
}

fn orig_head<H: HashKind>(refs: &dyn RefStore<H>) -> Result<Option<Id<H>>> {
    match refs.read(RefName::new(b"ORIG_HEAD")?)? {
        Some(fori_refs::Target::Direct(id, _)) => Ok(Some(id)),
        Some(_) => Err(Error::invalid("cannot replace symbolic ORIG_HEAD during rebase")),
        None => Ok(None),
    }
}

fn check_origin<H: HashKind>(
    refs: &dyn RefStore<H>,
    previous: Option<Id<H>>,
    original: Id<H>,
) -> Result<Option<Id<H>>> {
    // A concurrent merge can record our rollback tip before losing the index lock.
    let current = orig_head(refs)?;
    if current != previous && current != Some(original) {
        return Err(Error::invalid("ORIG_HEAD changed during rebase; inspect the checkout before recovering"));
    }
    Ok(current)
}

fn detach<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    request: &Request<'_>,
    (previous, original): (Option<Id<H>>, Id<H>),
    checkout: (&[u8], Id<H>),
    onto: Id<H>,
    initial: Id<H>,
) -> Result<()> {
    check_checkout(refs, checkout.0, checkout.1)?;
    let expected = check_origin(refs, previous, original)?;
    update_direct(ctx, refs, checkout, b"ORIG_HEAD", expected, original, b"rebase: updating ORIG_HEAD")?;
    let hex = onto.hex();
    let target = if request.onto.is_empty() { hex.as_bytes() } else { request.onto };
    let start = [request.action, b" (start): checkout ", target].concat();
    move_checkout(ctx, refs, checkout, None, initial, &start).inspect_err(|_| {
        // A reftable compaction can fail after publishing the detach.
        if let Ok(head) = refs::store::<H>(ctx).and_then(|store| store.resolve(RefName::new(b"HEAD")?))
            && let Some(hint) =
                detach_advice(&head, initial, ctx.repo.layout.git_dir.join("rebase-merge/git-rebase-todo").is_file())
        {
            eprintln!("{hint}");
        }
    })?;
    if request.checkout_hook {
        let _ = ctx.hook(Hook::PostCheckout(checkout.1.hex().as_str(), initial.hex().as_str(), true))?;
        check_checkout(refs, b"HEAD", initial)?;
    }
    Ok(())
}

// A same-tip switch can occur in the preparing hook, before the ref lock exists.
fn update_direct<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    checkout: (&[u8], Id<H>),
    name: &[u8],
    old: Option<Id<H>>,
    next: Id<H>,
    message: &[u8],
) -> Result<()> {
    let edit = Edit {
        name: RefName::new(name)?,
        expected: old.map_or(Expected::Missing, Expected::Direct),
        change: Change::Set(next),
        follow: Follow::NoDeref,
        message,
    };
    refs::publish_with(ctx, refs, &[edit], false, || check_checkout(refs, checkout.0, checkout.1))
}

fn move_checkout<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    (name, old): (&[u8], Id<H>),
    branch: Option<RefName<'_>>,
    next: Id<H>,
    message: &[u8],
) -> Result<()> {
    move_as(ctx, refs, (name, old), branch, next, message, None)
}

fn move_as<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    (name, old): (&[u8], Id<H>),
    branch: Option<RefName<'_>>,
    next: Id<H>,
    message: &[u8],
    dated: Option<(&fori_odb::ObjectStore<H>, &[u8])>,
) -> Result<()> {
    let change = branch.map_or(Change::Set(next), Change::Symbolic);
    let target = branch.map_or(b"HEAD".as_slice(), RefName::as_bytes);
    let expected = if name == b"HEAD" {
        Expected::Direct(old)
    } else if branch.is_some() {
        Expected::Symbolic(RefName::new(name)?)
    } else {
        // Detach reports an old ID, not a symbolic target, to transaction hooks.
        Expected::Id(old)
    };
    let edit = Edit { name: RefName::new(b"HEAD")?, expected, change, follow: Follow::NoDeref, message };
    let check = || {
        check_checkout(refs, name, old)?;
        if let Some(branch) = branch
            && !matches!(refs.read(branch)?, Some(fori_refs::Target::Direct(id, _)) if id == next)
        {
            return Err(Error::invalid("branch changed during rebase; inspect the checkout before recovering"));
        }
        Ok(())
    };
    check()?;
    if let Some((objects, actor)) = dated {
        refs::publish_as_in(ctx, objects, refs, &[edit], actor, check)?;
    } else {
        refs::publish_with(ctx, refs, &[edit], false, check)?;
    }
    check_checkout(refs, target, next).inspect_err(|_| {
        eprintln!("hint: Rebase updated HEAD to {next} (previously {old}); verify the checkout before continuing. Do not replay the commits.");
    })
}

// Git's commit subprocess dates both the commit and its HEAD log; direct picks only date the object.
fn advance_commit<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    old: Id<H>,
    next: Id<H>,
    log: &[u8],
) -> Result<()> {
    if !machine.opts.author_date {
        return advance_head(ctx, machine.refs, old, next, log);
    }
    let mut raw = Vec::new();
    machine.objects.read(&next, &mut raw)?;
    let commit = Commit::<H>::parse(&raw)?;
    let actor =
        commit.headers().find_map(|h| h.value(b"committer")).ok_or_else(|| Error::corrupt("missing committer"))?;
    move_as(ctx, machine.refs, (b"HEAD", old), None, next, log, Some((machine.objects, actor)))
}

fn advance_head<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    old: Id<H>,
    next: Id<H>,
    log: &[u8],
) -> Result<()> {
    move_checkout(ctx, refs, (b"HEAD", old), None, next, log)
}

fn starts_fold(journal: &Journal, pos: usize) -> Result<bool> {
    Ok(pos < journal.count()
        && matches!(journal.line(pos)?.split(u8::is_ascii_whitespace).next(), Some(b"fixup" | b"f" | b"squash" | b"s")))
}

fn rewrite<H: HashKind>(data: &mut Vec<u8>, old: Id<H>, new: Id<H>) {
    data.extend_from_slice(old.hex().as_bytes());
    data.push(b' ');
    data.extend_from_slice(new.hex().as_bytes());
    data.push(b'\n');
}

fn update<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    name: &[u8],
    expected: Expected<'_, H>,
    change: Change<'_, H>,
    log: &[u8],
) -> Result<()> {
    let edit = Edit { name: RefName::new(name)?, expected, change, follow: Follow::NoDeref, message: log };
    refs::publish(ctx, refs, &[edit], false)
}

// A callback may amend the detached tip, but cannot transfer ownership of the graph.
struct GraphReceipt<H: HashKind> {
    root: Option<Receipt<H>>,
}

impl<H: HashKind> GraphReceipt<H> {
    fn capture(ctx: &Context<'_>, sentinel: Option<Id<H>>) -> Result<Self> {
        Ok(Self { root: Receipt::root(ctx, sentinel)? })
    }

    fn check(
        &self,
        ctx: &Context<'_>,
        refs: &dyn RefStore<H>,
        labels: &topology::Labels<H>,
        updates: &updates::Updates<H>,
        action: &str,
    ) -> Result<()> {
        labels.check_cleanup(ctx, action)?;
        if Receipt::root(ctx, self.root.map(|r| r.id))? != self.root {
            return Err(Error::invalid(format!(
                "squash-onto changed during {action}; inspect the journal before recovering"
            )));
        }
        labels.check(refs, action)?;
        updates.check(ctx)
    }
}

// An editor or exec can add a draft writer. An unused non-file is not an error,
// but never grant permission to replace it if a later row does need a draft.
fn optional_draft(ctx: &Context<'_>) -> Result<Option<Stamp>> {
    let path = ctx.repo.layout.git_dir.join("COMMIT_EDITMSG");
    match path.symlink_metadata() {
        Ok(meta) => Ok(meta.is_file().then(|| Stamp::from_metadata(&meta))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("stat", path, e)),
    }
}

impl<H: HashKind> Chain<H> {
    fn capture_draft(&self, ctx: &Context<'_>, request: &Request<'_>) -> Result<Option<Stamp>> {
        let prepare = request.commit_hook && has_hook(ctx, "prepare-commit-msg")?;
        let writes = self.picks.iter().any(|pick| match pick.commit {
            Outcome::Empty(_) => true,
            Outcome::Commit(..) => {
                (pick.mode == fold::Mode::Merge && !request.strategy.has_options())
                    || (prepare && !pick.mode.edits_fold())
            }
            _ => false,
        });
        if writes {
            let path = ctx.repo.layout.git_dir.join("COMMIT_EDITMSG");
            super::check_locks([path.with_extension("lock")])?;
            Stamp::get(&path)
        } else if request.interactive {
            optional_draft(ctx)
        } else {
            Ok(None)
        }
    }

    /// A resolution editor can change the first parent after preflight.
    /// Descendant trees are unchanged; re-encode only their parent links.
    fn reparent(&mut self, tip: Id<H>) -> Result<()> {
        if self.start.tip.is_null() || self.picks.iter().any(|p| p.mode == fold::Mode::Merge) {
            // The resolution replaced a placeholder in a private DAG. A reset
            // can return to an earlier parent, and a join must be rewritten
            // on both sides before the old private objects are discarded.
            let mut rewritten = std::collections::HashMap::from([(self.start.tip, tip)]);
            for pick in &mut self.picks {
                let Outcome::Commit(id, body) = &mut pick.commit else { continue };
                Self::replace_parents(body, &rewritten)?;
                let old = *id;
                *id = hash_object(ObjectKind::Commit, body)?;
                rewritten.insert(old, *id);
            }
            if let Some(end) = rewritten.get(&self.end.tip) {
                self.end.tip = *end;
            }
        } else {
            self.end.tip = Self::relink(&mut self.picks, tip)?;
        }
        self.start.tip = tip;
        Ok(())
    }
    fn replace_parents(body: &mut [u8], replaced: &std::collections::HashMap<Id<H>, Id<H>>) -> Result<()> {
        for line in body.split_mut(|b| *b == b'\n').skip(1) {
            let Some(field) = line.strip_prefix(b"parent ") else { break };
            if let Some(parent) = replaced.get(&Id::<H>::parse(field)?) {
                Self::set_parent(line, *parent)?;
            }
        }
        Ok(())
    }
    fn set_parent(line: &mut [u8], parent: Id<H>) -> Result<()> {
        let field = line.get_mut(b"parent ".len()..).ok_or_else(|| Error::corrupt("invalid parent field"))?;
        let hex = parent.hex();
        if field.len() != hex.as_bytes().len() {
            return Err(Error::corrupt("invalid parent length"));
        }
        field.copy_from_slice(hex.as_bytes());
        Ok(())
    }
    fn relink(picks: &mut [Pick<H>], tip: Id<H>) -> Result<Id<H>> {
        let mut parent = tip;
        let mut group_parent = None;
        for pick in picks {
            if let Outcome::Commit(id, body) = &mut pick.commit {
                if matches!(pick.mode, fold::Mode::Pick | fold::Mode::Reword) {
                    group_parent = Some(parent);
                }
                // An amendment at the start of the remaining list keeps HEAD's parents.
                if let Some(base) = group_parent {
                    let line =
                        body.split_mut(|b| *b == b'\n').nth(1).ok_or_else(|| Error::corrupt("missing parent"))?;
                    Self::set_parent(line, base)?;
                }
                *id = hash_object(ObjectKind::Commit, body)?;
                parent = *id;
            }
        }
        Ok(parent)
    }
    fn publish(
        mut self,
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        request: &Request<'_>,
        original: Original<'_, H>,
        mut journal: Journal,
        resume: Option<control::Resume<H>>,
    ) -> Result<ExitStatus> {
        let refs = machine.refs;
        let objects = machine.objects;
        let Original {
            original,
            previous_orig,
            draft,
            checkout,
            checkout_name,
            saved,
            branch,
            mut updates,
            mut labels,
            notes,
        } = original;
        let advice = ctx.repo.config.boolean("advice.mergeconflict", true)?;
        // A resumed journal is already public. In particular --skip resets
        // the conflict before locking the todo, but must not check out the
        // next pick until its todo update succeeds.
        // A filter can observe a removal and re-addition even when the final
        // blob matches the starting index (e.g. after an attributes change).
        let filtered = ctx.repo.config.entries().any(|(_, key, _)| {
            key.starts_with(b"filter.") && (key.ends_with(b".smudge") || key.ends_with(b".process"))
        });
        let index_hook = resume.is_none() && has_hook(ctx, "post-index-change")?;
        let transaction = resume.is_none() && has_hook(ctx, "reference-transaction")?;
        let early = !request.interactive && (index_hook || transaction);
        let observed = resume.is_some()
            || early
            || filtered
            || journal.observed()
            || journal.has_labels()
            || journal.edits_merge()
            || request.commit_hook
            || (resume.is_none() && (request.checkout_hook || request.detach_first));
        // Git folds an unchanged prefix of literal picks into the start checkout.
        let mut initial = self.start.tip;
        let mut initial_tree = self.start.tree;
        let mut skipped = 0;
        if resume.is_none() && !request.root {
            for (i, pick) in self.picks.iter().enumerate() {
                if !matches!(pick.commit, Outcome::FastForward) || !journal.line(i)?.starts_with(b"pick ") {
                    break;
                }
                initial = pick.source;
                initial_tree = pick.plan.merged.root;
                skipped = i.saturating_add(1);
            }
        }
        let install_commit = |pick: &Pick<H>| -> Result<()> {
            if let Outcome::Commit(id, body) = &pick.commit
                && !pick.mode.edits_fold()
                && objects.write(ObjectKind::Commit, body)? != *id
            {
                return Err(Error::corrupt("rebase commit id changed"));
            }
            Ok(())
        };
        if !observed {
            for pick in &self.picks {
                if !matches!(pick.commit, Outcome::FastForward) {
                    pick.plan.install(objects, &self.pending)?;
                }
                install_commit(pick)?;
            }
        }
        let operation = if resume.as_ref().is_some_and(|r| r.skip) {
            switch::Operation::DiscardTracked
        } else {
            switch::Operation::Switch
        };
        if early {
            if !request.autostash {
                journal.open(ctx, branch, original, self.start.tip, request, false)?;
            }
            if let state::Publication::Stopped = journal.advance(ctx, 0)? {
                return Ok(ExitStatus::Failure);
            }
            if journal.count() == 1 && journal.line(0)? == b"noop" {
                state::state(ctx, "rebase-merge/done", b"noop\n")?;
                state::state(ctx, "rebase-merge/git-rebase-todo", b"")?;
            }
        }
        // Publish rollback data before the first tracked write, not between
        // checkout and detach. Interactive and observed starts already did so.
        let opening = if resume.is_none() && !early && !request.interactive && !request.autostash {
            super::check_locks([ctx.repo.layout.index_file.with_added_extension("lock")])?;
            let opening = journal.start(ctx, branch, original, self.start.tip, request)?;
            check_checkout(refs, checkout_name, checkout.tip)?;
            check_origin(refs, previous_orig, original)?;
            Some(opening)
        } else {
            None
        };
        if resume.is_none() && request.merges && !request.interactive {
            journal.strip_headings::<H>()?;
        }
        let mut visible = if observed { initial_tree } else { self.end.tree };
        // Continuing a resolution already published the index. A redundant
        // checkout would erase REUC; only another pick or reset may do that.
        let already_visible = resume.as_ref().is_some_and(|saved| !saved.skip) && (observed || self.picks.is_empty());
        if !already_visible
            && !switch::transition(
                ctx,
                objects,
                Some(checkout.tree),
                visible,
                (operation, switch::Ignored::Overwrite),
                true,
            )?
        {
            if operation == switch::Operation::DiscardTracked {
                return Err(Error::invalid("could not discard worktree changes"));
            }
            if resume.is_none() {
                if let Some(Receipt { id, .. }) = saved {
                    // No HEAD update took place. Restore against the original
                    // tree, retaining the journal until the changes are safe.
                    let restore = merge::restore::Restore::plan(ctx, objects, id, checkout.tree)?;
                    check_saved(ctx, false, saved)?;
                    check_restore(ctx, refs, checkout_name, checkout.tip)?;
                    restore.apply(ctx, objects, refs)?;
                }
                if let Some(opening) = &opening {
                    let dir = ctx.repo.layout.git_dir.join("rebase-merge");
                    state::retire_rebase_with(&dir, saved.map(|s| s.id), || opening.check(ctx))?;
                } else {
                    updates.check(ctx)?;
                    labels.check_cleanup(ctx, "checkout")?;
                    check_saved(ctx, false, saved)?;
                    journal.finish(ctx, saved)?;
                }
                eprintln!("error: could not detach HEAD");
            }
            return Ok(ExitStatus::Failure);
        }
        let mut rewritten = Vec::new();
        // Every member of a fixup chain maps to its final commit, not the
        // temporary HEAD published while applying each intermediate patch.
        let mut folding = Vec::new();
        let mut retry = None;
        let resume_resolution = resume.as_ref().is_some_and(|saved| !saved.skip);
        let rescheduled = resume.as_ref().and_then(|saved| saved.rescheduled);
        let (onto, completed) = if let Some(saved) = resume {
            retry = saved.retry;
            rewritten = saved.rewritten;
            folding = saved.folding;
            folding.extend(saved.resolved);
            if !starts_fold(&journal, saved.completed)? {
                for source in folding.drain(..) {
                    rewrite(&mut rewritten, source, self.start.tip);
                }
            }
            if let Some(control::Attempt { active, auto }) = rescheduled {
                if let Some(tree) = auto {
                    update(ctx, refs, b"AUTO_MERGE", Expected::Direct(tree), Change::Delete, b"")?;
                }
                update(ctx, refs, b"REBASE_HEAD", Expected::Direct(active), Change::Delete, b"")?;
            } else {
                for name in ["message", "patch", "stopped-sha", "amend", "current-fixups", "rewritten-pending"] {
                    state::discard(ctx, &format!("rebase-merge/{name}"))?;
                }
                control::clear_pick(ctx, refs)?;
            }
            // A rescheduled command occupies both a done row and a todo row.
            // Recount when reopening rather than trusting the old progress total.
            journal.begin(ctx)?;
            (saved.onto, saved.completed)
        } else {
            if let Some(opening) = &opening {
                opening.check(ctx)?;
            }
            updates.save(ctx)?;
            if !early
                && opening.is_none()
                && let state::Publication::Stopped = journal.advance(ctx, 0)?
            {
                return Ok(ExitStatus::Failure);
            }
            detach(
                ctx,
                refs,
                request,
                (previous_orig, original),
                (checkout_name, checkout.tip),
                self.start.tip,
                initial,
            )?;
            // Git requires a clean worktree again after the hook of the start checkout.
            if request.checkout_hook && edit::dirtied(ctx, machine, checkout.tree, initial_tree)? {
                return Ok(ExitStatus::Failure);
            }
            // sequencer_continue and pick_commits refresh on opposite sides of end.
            let refresh = || -> Result<()> {
                if index_hook {
                    let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
                    let mut updates = crate::effects::index::Updates::for_image(&image);
                    updates.force_write = true;
                    crate::effects::index::LockedIndex::after_preflight(ctx, image)?
                        .check(ctx, updates)?
                        .publish(ctx)?;
                }
                Ok(())
            };
            refresh()?;
            journal.begin(ctx)?;
            refresh()?;
            (self.start.tip, skipped)
        };
        if rescheduled.is_none() {
            state::finish_merge(ctx, refs)?;
            if machine.rerere && resume_resolution {
                crate::rerere::record::<H>(ctx)?;
            }
            state::operation_head(ctx, refs, b"REBASE_HEAD", None)?;
        }
        let mut head = initial;
        let mut picks = self.picks.into_iter();
        for _ in 0..skipped {
            picks.next();
        }
        if skipped != 0 && starts_fold(&journal, skipped)? {
            folding.push(initial);
        }
        let mut prior = draft;
        let mut refresh_draft = false;
        let mut cursor = completed;
        let mut reload_from = None;
        let mut graph = journal.has_labels();
        let checkpoint = GraphReceipt::capture(ctx, self.sentinel)?;
        // The plan names unsigned commits. Each signature changes the parents of what follows.
        let mut signed = std::collections::HashMap::new();
        loop {
            // Both exec and a message editor can edit the live todo, even
            // when it was empty. Check before deciding the sequence is done.
            if let Some(old) = reload_from.take()
                && let Some(replacement) =
                    edit::reload(ctx, machine, request, (&journal, self.sentinel), cursor, old, head).map_err(|e| {
                        match e.reason() {
                            fori_core::Reason::Unsupported(reason) => {
                                Error::invalid(format!("cannot resume edited rebase: {reason}"))
                            }
                            _ => e,
                        }
                    })?
            {
                // A changed HEAD or todo must not silently repin a pending external reset.
                for (key, target) in &replacement.chain.resets {
                    if self.resets.get(key).is_some_and(|old| old != target) {
                        return Err(Error::invalid("rebase reset target changed; inspect the remaining todo"));
                    }
                }
                journal = replacement.journal;
                graph = journal.has_labels();
                journal.begin(ctx)?;
                updates.prepare(ctx, refs, &journal, &[])?;
                updates.save(ctx)?;
                visible = replacement.chain.start.tree;
                self.pending = replacement.chain.pending;
                self.resets = replacement.chain.resets;
                self.end = replacement.chain.end;
                picks = replacement.chain.picks.into_iter();
            }
            let count = journal.count();
            if cursor >= count {
                break;
            }
            if refresh_draft {
                prior = optional_draft(ctx)?;
                refresh_draft = false;
            }
            let pos = cursor;
            let number = pos.saturating_add(1);
            cursor = number;
            // A post-commit hook can interrupt this pick. Keep all completed
            // mappings visible for upstream's --continue and post-rewrite.
            if (request.commit_hook || pos == completed) && !rewritten.is_empty() {
                state::state(ctx, "rebase-merge/rewritten-list", &rewritten)?;
            }
            if request.commit_hook && !folding.is_empty() {
                let mut pending = Vec::new();
                for id in &folding {
                    pending.extend_from_slice(id.hex().as_bytes());
                    pending.push(b'\n');
                }
                state::state(ctx, "rebase-merge/rewritten-pending", &pending)?;
            }
            // Keep a displaced reset pending. Never check out a newer revision and
            // then publish children that were prepared on the previous one.
            let (verb, args) = edit::word(journal.line(pos)?);
            if matches!(verb, b"label" | b"l") {
                labels.check_cleanup(ctx, "label")?;
                check_checkout(refs, b"HEAD", head)?;
            }
            if matches!(verb, b"update-ref" | b"u") {
                updates.check(ctx)?;
                check_checkout(refs, b"HEAD", head)?;
            }
            let reset = if matches!(verb, b"reset" | b"t") {
                let key = topology::reset_key(args);
                let resolve = || -> Result<Id<H>> {
                    Ok(match labels.reset(refs, key)? {
                        None if key == topology::NEW_ROOT => {
                            self.sentinel.ok_or_else(|| Error::invalid("missing root checkpoint"))?
                        }
                        Some(id) => id,
                        None if matches!(key, b"HEAD" | b"@") => head,
                        None => {
                            let id = ranges::commit(ctx, objects, key)?;
                            if self.resets.get(key) != Some(&id) {
                                return Err(Error::invalid("rebase reset target changed; inspect the remaining todo"));
                            }
                            id
                        }
                    })
                };
                let target = resolve()?;
                let tree = revision::tree(objects, target, &mut Vec::new())?;
                if tree != visible {
                    // A graph reset changes branches; it is not permission to discard edits made since the last pick.
                    if edit::changed(ctx, machine, visible)? {
                        return Err(Error::invalid("rebase reset left pending; save your changes before continuing"));
                    }
                    // A clean filter can run while checking the worktree.
                    if resolve()? != target {
                        return Err(Error::invalid("rebase reset target changed; inspect the remaining todo"));
                    }
                }
                check_checkout(refs, b"HEAD", head)?;
                Some((key, target, tree))
            } else {
                None
            };
            let state::Publication::Running(line) = journal.advance(ctx, number)? else {
                return Ok(ExitStatus::Failure);
            };
            if !request.quiet && (line != b"noop" || count > 1) {
                let end = if request.verbose.is_some() { '\n' } else { '\r' };
                eprint!("Rebasing ({number}/{count}){end}");
            }
            if request.commit_hook && !line.starts_with(b"pick ") {
                state::discard(ctx, "rebase-merge/author-script")?;
            }
            let mut fields = line.splitn(2, u8::is_ascii_whitespace);
            match fields.next() {
                Some(b"noop" | b"drop" | b"d") => continue,
                Some(b"label" | b"l") => {
                    let key = fields.next().ok_or_else(|| Error::invalid("missing label"))?;
                    labels.mark(ctx, refs, key, head)?;
                    continue;
                }
                Some(b"reset" | b"t") => {
                    let (key, target, tree) = reset.ok_or_else(|| Error::corrupt("missing planned reset"))?;
                    if tree != visible {
                        if !switch::transition(
                            ctx,
                            objects,
                            Some(visible),
                            tree,
                            (switch::Operation::Switch, switch::Ignored::Overwrite),
                            true,
                        )? {
                            return journal.retry(ctx, pos);
                        }
                        visible = tree;
                    }
                    if head == target {
                        continue;
                    }
                    let log = [request.action, b" (reset): '", key, b"'"].concat();
                    advance_head(ctx, refs, head, target, &log)?;
                    head = target;
                    continue;
                }
                Some(b"update-ref" | b"u") => {
                    updates.mark(ctx, fields.next().ok_or_else(|| Error::invalid("missing update-ref name"))?, head)?;
                    continue;
                }
                Some(b"exec" | b"x" | b"break" | b"b") => {
                    if !rewritten.is_empty() {
                        state::state(ctx, "rebase-merge/rewritten-list", &rewritten)?;
                    }
                    let command = fields.next().map(<[u8]>::trim_ascii_start);
                    let next = match edit::observe(ctx, machine, head, command, request.quiet)? {
                        std::ops::ControlFlow::Break(ExitStatus::Failure) if request.reschedule => {
                            return journal.retry(ctx, pos);
                        }
                        std::ops::ControlFlow::Break(status) => return Ok(status),
                        std::ops::ControlFlow::Continue(id) => id,
                    };
                    check_checkout(refs, b"HEAD", next)?;
                    checkpoint.check(ctx, refs, &labels, &updates, "exec")?;
                    reload_from = Some(head);
                    refresh_draft = true;
                    head = next;
                    continue;
                }
                _ => {}
            }
            let mut pick = picks.next().ok_or_else(|| Error::corrupt("missing rebase pick"))?;
            if !request.force
                && !request.apply
                && machine.opts.signing.is_none()
                && pick.mode == fold::Mode::Pick
                && matches!(&pick.commit, Outcome::Commit(id, _) if *id == pick.source)
            {
                // A no-op reword can leave the next planned pick identical
                // to its original commit. Do not publish a synthetic merge.
                pick.commit = Outcome::FastForward;
            }
            let mut unsigned = None;
            if machine.opts.signing.is_some()
                && let Outcome::Commit(id, body) = &mut pick.commit
            {
                unsigned = Some(*id);
                Self::replace_parents(body, &signed)?;
                *id = hash_object(ObjectKind::Commit, body)?;
            }
            if pick.mode == fold::Mode::Merge
                && let Outcome::Commit(_, body) = &pick.commit
                && Commit::<H>::parse(body)?.parents().next() != Some(head)
            {
                return Err(Error::invalid("planned rebase merge no longer follows HEAD"));
            }
            let next_folds = starts_fold(&journal, number)?;
            let strategy_merge = pick.mode == fold::Mode::Merge && request.strategy.has_options();
            let start_strategy = |ctx: &Context<'_>| -> Result<()> {
                state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", None)?;
                state::operation_head(ctx, refs, b"ORIG_HEAD", Some(head))
            };
            let mut planned = None;
            let mut prepared = transaction;
            let mut wrote_draft = false;
            if observed {
                if !matches!(pick.commit, Outcome::FastForward) {
                    pick.plan.install(objects, &self.pending)?;
                }
                let tree = pick.plan.merged.root;
                if early {
                    let mut raw = Vec::new();
                    objects.read(&pick.source, &mut raw)?;
                    state::state(ctx, "rebase-merge/author-script", &Pause::author(&raw))?;
                }
                if pick.plan.merged.plan.clean() && (tree != visible || early) {
                    let applied = if transaction && !matches!(pick.commit, Outcome::FastForward) {
                        // Publish AUTO_MERGE while the index lock still protects the old index.
                        merge::checkout::installed(
                            ctx,
                            objects,
                            visible,
                            &pick.plan.merged,
                            [&pick.plan.ancestor, b"HEAD", &pick.plan.label],
                        )?
                    } else {
                        switch::transition(
                            ctx,
                            objects,
                            Some(visible),
                            tree,
                            (switch::Operation::Integrate, switch::Ignored::Overwrite),
                            true,
                        )?
                    };
                    if !applied {
                        let mut raw = Vec::new();
                        objects.read(&pick.source, &mut raw)?;
                        state::state(ctx, "rebase-merge/author-script", &Pause::author(&raw))?;
                        if !rewritten.is_empty() {
                            state::state(ctx, "rebase-merge/rewritten-list", &rewritten)?;
                        }
                        if pos == completed
                            && let Some(messages) = &retry
                        {
                            messages.stop(ctx, &folding, !next_folds)?;
                        } else if matches!(pick.mode, fold::Mode::Fixup | fold::Mode::Squash) {
                            fold::stop(
                                ctx,
                                objects,
                                head,
                                (pick.source, pick.mode),
                                &folding,
                                !next_folds,
                                &fold::signature(machine, ctx)?,
                            )?;
                        }
                        if pick.mode == fold::Mode::Merge {
                            // Git leaves the planned second parent and mode, but no message, on retry.
                            let body = match &pick.commit {
                                Outcome::Commit(_, body) => body,
                                Outcome::FastForward => &raw,
                                _ => return Err(Error::corrupt("missing planned merge commit")),
                            };
                            let parent = Commit::<H>::parse(body)?
                                .parents()
                                .nth(1)
                                .ok_or_else(|| Error::corrupt("missing planned merge parent"))?;
                            state::state(ctx, "MERGE_HEAD", parent.hex().as_bytes())?;
                            state::state(ctx, "MERGE_MODE", b"no-ff")?;
                            let name = line
                                .split(u8::is_ascii_whitespace)
                                .filter(|s| !s.is_empty())
                                .nth(3)
                                .unwrap_or_default();
                            eprintln!("error: could not even attempt to merge '{}'", String::from_utf8_lossy(name));
                        }
                        state::operation_head(ctx, refs, b"REBASE_HEAD", Some(pick.source))?;
                        return journal.retry(ctx, pos);
                    }
                    visible = tree;
                }
                if transaction && !matches!(pick.commit, Outcome::FastForward) {
                    state::state(ctx, "MERGE_MSG", &pick.plan.text)?;
                    state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", Some(pick.source))?;
                }
                if request.commit_hook
                    && !pick.mode.edits_fold()
                    && let Outcome::Commit(id, body) = &mut pick.commit
                {
                    let mut raw = Vec::new();
                    objects.read(&pick.source, &mut raw)?;
                    if !early {
                        state::state(ctx, "rebase-merge/author-script", &Pause::author(&raw))?;
                    }
                    if !transaction {
                        if strategy_merge {
                            start_strategy(ctx)?;
                        }
                        state::auto_merge(ctx, objects, tree, None)?;
                        state::state(ctx, "MERGE_MSG", &pick.plan.text)?;
                        if matches!(pick.mode, fold::Mode::Pick | fold::Mode::Reword) {
                            state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", Some(pick.source))?;
                        } else if pick.mode == fold::Mode::Merge {
                            let parent = Commit::<H>::parse(body)?.parents().nth(1);
                            let mut parent = parent.ok_or_else(|| Error::corrupt("missing merge parent"))?.to_string();
                            if strategy_merge {
                                // Git runs a separate merge here, which ends the line.
                                parent.push('\n');
                            }
                            state::state(ctx, "MERGE_HEAD", parent.as_bytes())?;
                            state::state(ctx, "MERGE_MODE", b"no-ff")?;
                        }
                    }
                    prepared = true;
                    let mut stopped = false;
                    if has_hook(ctx, "prepare-commit-msg")? {
                        let draft = Message::replay_checked(ctx, &pick.plan.text, prior)?;
                        wrote_draft = true;
                        let outcome = if pick.mode == fold::Mode::Merge {
                            merge_hook::<H>(ctx, Some(&draft), body)?
                        } else {
                            // Direct sequencer picks run hooks in the inherited environment.
                            draft.prepare(ctx)?
                        };
                        if outcome == HookOutcome::Veto {
                            eprintln!("error: 'prepare-commit-msg' hook failed");
                            stopped = true;
                        } else {
                            // Accept the hook's atomic save, not a later post-commit replacement.
                            let (raw, meta) = Message::budget().regular_file(draft.path())?;
                            prior = Some(Stamp::from_metadata(&meta));
                            let text = if pick.mode == fold::Mode::Merge {
                                raw.into()
                            } else {
                                direct_text(ctx, &machine.opts, &raw)?
                            };
                            let commit = Commit::<H>::parse(body)?;
                            if text != commit.message() {
                                body.truncate(body.len().saturating_sub(commit.message().len()));
                                body.extend_from_slice(&text);
                                pick.plan.text = text.into_owned();
                                planned = Some(*id);
                                *id = hash_object(ObjectKind::Commit, body)?;
                                if next_folds {
                                    Self::relink(picks.as_mut_slice(), *id)?;
                                }
                            }
                        }
                    }
                    if let Some(key) = machine.opts.signing.as_deref().filter(|_| !stopped) {
                        let edited = *id;
                        stopped = !record::signed::<H>(ctx, body, key, pick.mode == fold::Mode::Merge)?;
                        *id = hash_object(ObjectKind::Commit, body)?;
                        signed.extend(unsigned.into_iter().chain([edited]).map(|old| (old, *id)));
                    }
                    if stopped {
                        let original = Commit::<H>::parse(&raw)?;
                        let pause = Pause::prepare(ctx, objects, &raw, pick.plan.base, original.tree, machine.minimum)?;
                        if matches!(pick.mode, fold::Mode::Pick | fold::Mode::Reword | fold::Mode::Merge) {
                            if pick.mode == fold::Mode::Merge {
                                // Git maps a failed merge to the unchanged HEAD.
                                rewrite(&mut rewritten, pick.source, head);
                                state::state(ctx, "rebase-merge/rewritten-list", &rewritten)?;
                                if !wrote_draft && !strategy_merge {
                                    Message::replay_checked(ctx, &pick.plan.text, prior)?;
                                }
                            }
                            pause.save(ctx, pick.source, &pick.plan.text)?;
                        } else {
                            let text = fold::stop(
                                ctx,
                                objects,
                                head,
                                (pick.source, pick.mode),
                                &folding,
                                !next_folds,
                                &fold::signature(machine, ctx)?,
                            )?;
                            state::state(ctx, "MERGE_MSG", &text)?;
                            state::state(ctx, "rebase-merge/amend", format!("{head}\n").as_bytes())?;
                            pause.save(ctx, pick.source, &text)?;
                            Pause::amend_advice();
                        }
                        state::operation_head(ctx, refs, b"REBASE_HEAD", Some(pick.source))?;
                        return Ok(ExitStatus::Failure);
                    }
                }
                // A checkout refusal or veto must not leave an unreachable commit.
                install_commit(&pick)?;
            }
            let mut mapped = |ctx: &Context<'_>, rewritten: &mut Vec<u8>, head: Id<H>| -> Result<()> {
                let pending = !folding.is_empty();
                if !matches!(pick.commit, Outcome::Drop) {
                    folding.push(pick.source);
                }
                if !next_folds {
                    for source in folding.drain(..) {
                        rewrite(rewritten, source, head);
                    }
                    if request.commit_hook && pending {
                        state::discard(ctx, "rebase-merge/rewritten-pending")?;
                    }
                }
                Ok(())
            };
            let editing = line.starts_with(b"edit ") || line.starts_with(b"e ");
            let reword = pick.mode == fold::Mode::Reword
                || (pick.mode == fold::Mode::Merge
                    && matches!(line.split(u8::is_ascii_whitespace).nth(1), Some(b"-c")));
            let graph_edit = graph && reword;
            let subject = || line.splitn(3, |b| *b == b' ').nth(2).unwrap_or_default();
            let mut amend = |ctx: &mut Context<'_>, head: Id<H>, squash: Option<&[u8]>| {
                let at = continue_pick::Position { branch, onto, journal: &journal, completed: number };
                let edited = continue_pick::Resolution::amend(
                    ctx,
                    machine,
                    at,
                    head,
                    visible,
                    squash.map(|text| (pick.mode, text, pick.source)),
                )?;
                if let Some(new) = edited {
                    refresh_draft = true;
                    notes.amended(ctx, refs, objects, format!("{head} {new}\n").as_bytes());
                    check_checkout(refs, b"HEAD", new)?;
                    checkpoint.check(ctx, refs, &labels, &updates, if reword { "reword" } else { "fold" })?;
                } else if reword && !matches!(pick.commit, Outcome::FastForward) {
                    if !rewritten.is_empty() {
                        state::state(ctx, "rebase-merge/rewritten-list", &rewritten)?;
                    }
                    let mut raw = Vec::new();
                    objects.read(&pick.source, &mut raw)?;
                    let source = Commit::<H>::parse(&raw)?;
                    Pause::prepare(ctx, objects, &raw, pick.plan.base, source.tree, machine.minimum)?.save(
                        ctx,
                        pick.source,
                        &pick.plan.text,
                    )?;
                    state::operation_head(ctx, refs, b"REBASE_HEAD", Some(pick.source))?;
                    let hex = pick.source.hex();
                    let short = revision::abbreviated(objects, pick.source, &hex, machine.minimum)?;
                    eprintln!(
                        "Could not apply {}... {}",
                        String::from_utf8_lossy(short),
                        String::from_utf8_lossy(subject())
                    );
                }
                // A staging pre-commit hook changes the base of every remaining pick.
                reload_from = match edited {
                    Some(id) if reword && revision::tree(objects, id, &mut Vec::new())? != visible => Some(head),
                    // Even a no-op editor may follow a prepare hook that changed the planned parent.
                    _ if graph_edit => Some(planned.unwrap_or(head)),
                    _ => edited,
                };
                Ok::<_, Error>(edited)
            };
            let stop = |ctx: &Context<'_>, head: Id<H>, rewritten: &[u8]| -> Result<ExitStatus> {
                let mut raw = Vec::new();
                objects.read(&pick.source, &mut raw)?;
                let original = Commit::<H>::parse(&raw)?;
                let pause = Pause::prepare(ctx, objects, &raw, pick.plan.base, original.tree, machine.minimum)?;
                if !rewritten.is_empty() {
                    state::state(ctx, "rebase-merge/rewritten-list", rewritten)?;
                }
                state::operation_head(ctx, refs, b"REBASE_HEAD", Some(pick.source))?;
                let hex = pick.source.hex();
                let short = revision::abbreviated(objects, pick.source, &hex, machine.minimum)?;
                let mut text = pick.plan.text.clone();
                if matches!(pick.commit, Outcome::FastForward) {
                    text.push(b'\n');
                }
                pause.amend(ctx, pick.source, head, &text, editing.then(|| (short, subject())))
            };
            if matches!(pick.commit, Outcome::FastForward) {
                let log = [request.action, b": fast-forward"].concat();
                advance_head(ctx, refs, head, pick.source, &log)?;
                head = pick.source;
                if reword {
                    let Some(id) = amend(ctx, head, None)? else {
                        stop(ctx, head, &rewritten)?;
                        return Ok(ExitStatus::Failure);
                    };
                    head = id;
                    if !graph_edit {
                        Self::relink(picks.as_mut_slice(), head)?;
                    }
                }
                if editing {
                    return stop(ctx, head, &rewritten);
                }
                mapped(ctx, &mut rewritten, head)?;
                continue;
            }
            if let Outcome::Empty(pause) = pick.commit {
                if !rewritten.is_empty() {
                    state::state(ctx, "rebase-merge/rewritten-list", &rewritten)?;
                }
                state::auto_merge(ctx, objects, pick.plan.merged.root, None)?;
                state::state(ctx, "MERGE_MSG", &pick.plan.text)?;
                state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", Some(pick.source))?;
                Message::replay_checked(ctx, &pick.plan.text, prior)?;
                pause.save(ctx, pick.source, &pick.plan.text)?;
                state::operation_head(ctx, refs, b"REBASE_HEAD", Some(pick.source))?;
                let position = continue_pick::Position { branch, onto, journal: &journal, completed: number };
                position.empty(machine, pick.source, message::subject(&pick.plan.text))?;
                return Ok(ExitStatus::Failure);
            }
            if pick.mode == fold::Mode::Merge
                && let Outcome::Conflict(pause, _) = pick.commit
            {
                let key = line.split(u8::is_ascii_whitespace).filter(|s| !s.is_empty()).nth(3).unwrap_or_default();
                let (side, name) = match labels.reset(refs, key)? {
                    Some(id) => (id, [b"refs/rewritten/".as_slice(), key].concat()),
                    None => (ranges::commit(ctx, objects, key)?, key.to_vec()),
                };
                state::state(ctx, "rebase-merge/author-script", pause.author_script())?;
                state::state(ctx, "MERGE_MSG", &pick.plan.text)?;
                state::state(ctx, "MERGE_HEAD", side.hex().as_bytes())?;
                state::state(ctx, "MERGE_MODE", b"no-ff")?;
                let bases = ranges::history(ctx, objects)?.merge_bases(head, &[side])?;
                let options = fori_diff::merge::Options { labels: [b"", b"HEAD", &name], ..machine.strategy };
                let installed = merge::integrate(ctx, objects, merge::Input::Resolved([head, side], bases), &options)
                    .and_then(|(merged, base)| {
                        if merged.plan.clean() {
                            return Err(Error::invalid("rebase merge no longer conflicts"));
                        }
                        let done = merge::checkout::publish(ctx, objects, visible, &merged, [&base, b"HEAD", &name])?;
                        Ok(done.then_some(merged))
                    });
                let merged = match installed {
                    Ok(Some(merged)) => merged,
                    failed => {
                        if let Err(error) = failed {
                            eprintln!("error: {error}");
                        }
                        // Nothing was checked out. As for a clean merge, leave the command to be repeated.
                        eprintln!("error: could not even attempt to merge '{}'", String::from_utf8_lossy(key));
                        state::discard(ctx, "MERGE_MSG")?;
                        state::operation_head(ctx, refs, b"REBASE_HEAD", Some(pick.source))?;
                        return journal.retry(ctx, pos);
                    }
                };
                let mut output = Vec::new();
                merge::display(&mut output, &merged.plan, [b"HEAD", &name], false)?;
                ctx.out.write_all(&output).map_err(crate::output_error)?;
                merge::submodule_advice(&merged.plan, &ctx.repo.config)?;
                if machine.rerere {
                    crate::rerere::record_with::<H>(ctx, machine.opts.rerere_auto)?;
                }
                // Git maps a failed merge to the unchanged HEAD.
                rewrite(&mut rewritten, pick.source, head);
                state::state(ctx, "rebase-merge/rewritten-list", &rewritten)?;
                pause.save(ctx, pick.source, &pick.plan.text)?;
                state::operation_head(ctx, refs, b"REBASE_HEAD", Some(pick.source))?;
                let hex = pick.source.hex();
                let short = revision::abbreviated(objects, pick.source, &hex, machine.minimum)?;
                eprintln!("Could not apply {}... {}", String::from_utf8_lossy(short), String::from_utf8_lossy(key));
                return Ok(ExitStatus::Failure);
            }
            if let Outcome::Conflict(pause, messages) = pick.commit {
                if !rewritten.is_empty() {
                    state::state(ctx, "rebase-merge/rewritten-list", &rewritten)?;
                }
                let step = pick.plan;
                if !merge::checkout::installed(
                    ctx,
                    objects,
                    self.end.tree,
                    &step.merged,
                    [&step.ancestor, b"HEAD", &step.label],
                )? {
                    return Ok(ExitStatus::Failure);
                }
                ctx.out.write_all(&step.output).map_err(crate::output_error)?;
                merge::submodule_advice(&step.merged.plan, &ctx.repo.config)?;
                let combined = if matches!(
                    pick.mode,
                    fold::Mode::Fixup | fold::Mode::Squash | fold::Mode::Replace | fold::Mode::EditFixup
                ) {
                    state::state(ctx, "rebase-merge/amend", format!("{head}\n").as_bytes())?;
                    Some(match messages {
                        Some(messages) => messages.stop(ctx, &folding, !next_folds)?,
                        None => fold::stop(
                            ctx,
                            objects,
                            head,
                            (pick.source, pick.mode),
                            &folding,
                            !next_folds,
                            &fold::signature(machine, ctx)?,
                        )?,
                    })
                } else {
                    None
                };
                let text = combined.as_deref().unwrap_or(&step.text);
                state::state(ctx, "MERGE_MSG", text)?;
                if combined.is_none() {
                    state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", Some(pick.source))?;
                }
                let hex = pick.source.hex();
                let short = revision::abbreviated(objects, pick.source, &hex, machine.minimum)?;
                let short = String::from_utf8_lossy(short);
                let title = String::from_utf8_lossy(message::reflog_title(&step.text));
                eprintln!("error: could not apply {short}... {title}");
                if advice {
                    // Rebase advice from Git sequencer.c.
                    eprintln!(
                        "hint: Resolve all conflicts manually, mark them as resolved with\nhint: \"git add/rm <conflicted_files>\", then run \"git rebase --continue\".\nhint: You can instead skip this commit: run \"git rebase --skip\".\nhint: To abort and get back to the state before \"git rebase\", run \"git rebase --abort\".\nhint: Disable this message with \"git config set --global advice.mergeConflict false\""
                    );
                }
                state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", None)?;
                if machine.rerere {
                    crate::rerere::record_with::<H>(ctx, machine.opts.rerere_auto)?;
                }
                pause.save(ctx, pick.source, text)?;
                state::operation_head(ctx, refs, b"REBASE_HEAD", Some(pick.source))?;
                if combined.is_some() {
                    Pause::amend_advice();
                } else {
                    eprintln!("Could not apply {short}... # {}", title.trim_end());
                }
                return Ok(ExitStatus::Failure);
            }
            if strategy_merge && !prepared {
                start_strategy(ctx)?;
            }
            if !prepared {
                state::auto_merge(ctx, objects, pick.plan.merged.root, None)?;
            }
            if pick.mode.edits_fold() && !matches!(pick.commit, Outcome::Drop) {
                state::operation_head(ctx, refs, b"REBASE_HEAD", Some(pick.source))?;
                let Some(id) = amend(ctx, head, Some(&pick.plan.text))? else {
                    let mut raw = Vec::new();
                    objects.read(&pick.source, &mut raw)?;
                    let tree = Commit::<H>::parse(&raw)?.tree;
                    let pause = Pause::prepare(ctx, objects, &raw, pick.plan.base, tree, machine.minimum)?;
                    let mode = if line.starts_with(b"squash ") || line.starts_with(b"s ") {
                        fold::Mode::Squash
                    } else {
                        fold::Mode::EditFixup
                    };
                    let text = fold::stop(
                        ctx,
                        objects,
                        head,
                        (pick.source, mode),
                        &folding,
                        !next_folds,
                        &fold::signature(machine, ctx)?,
                    )?;
                    state::state(ctx, "MERGE_MSG", &text)?;
                    state::state(ctx, "rebase-merge/amend", format!("{head}\n").as_bytes())?;
                    pause.save(ctx, pick.source, &text)?;
                    Pause::amend_advice();
                    return Ok(ExitStatus::Failure);
                };
                head = id;
                Self::relink(picks.as_mut_slice(), head)?;
                state::operation_head(ctx, refs, b"REBASE_HEAD", None)?;
                mapped(ctx, &mut rewritten, head)?;
                continue;
            }
            if !prepared && matches!(pick.mode, fold::Mode::Pick | fold::Mode::Reword) {
                // A peer can take the lock after preflight. Never publish HEAD past a failed draft.
                if let Err(error) = state::state(ctx, "MERGE_MSG", &pick.plan.text) {
                    eprintln!("error: {error}");
                    return journal.retry(ctx, pos);
                }
                state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", Some(pick.source))?;
            }
            let title = if machine.opts.direct_cleanup() != Cleanup::Verbatim
                && let Outcome::Commit(_, body) = &pick.commit
            {
                message::reflog_title(Commit::<H>::parse(body)?.message())
            } else {
                message::subject(&pick.plan.text)
            };
            if pick.mode == fold::Mode::Merge
                && let Outcome::Commit(id, ref body) = pick.commit
            {
                let log = if strategy_merge {
                    let mut output = Vec::new();
                    merge::display(&mut output, &pick.plan.merged.plan, [b"HEAD", &pick.plan.label], false)?;
                    ctx.out.write_all(&output).map_err(crate::output_error)?;
                    let mut raw = Vec::new();
                    objects.read(&id, &mut raw)?;
                    let other = Commit::<H>::parse(&raw)?
                        .parents()
                        .nth(1)
                        .ok_or_else(|| Error::corrupt("missing merge parent"))?;
                    format!("merge {other}: Merge made by the 'ort' strategy.").into_bytes()
                } else {
                    // Keep an atomic save by prepare-commit-msg instead of overwriting it again.
                    if !wrote_draft {
                        let draft = Message::replay_checked(ctx, &pick.plan.text, prior)?;
                        if !picks.as_slice().is_empty() {
                            let (raw, meta) = Message::budget().regular_file(draft.path())?;
                            if raw != pick.plan.text {
                                return Err(Error::invalid("commit message changed after rebase merge"));
                            }
                            prior = Some(Stamp::from_metadata(&meta));
                        }
                    }
                    [request.action, b" (merge): ", title].concat()
                };
                advance_commit(ctx, machine, head, id, &log)?;
                if request.commit_hook {
                    merge_hook::<H>(ctx, None, body)?;
                    check_checkout(refs, b"HEAD", id)?;
                }
                state::finish_merge(ctx, refs)?;
                if request.commit_hook {
                    checkpoint.check(ctx, refs, &labels, &updates, "merge commit")?;
                }
                if strategy_merge && !request.quiet {
                    ctx.line(b"Merge made by the 'ort' strategy.")?;
                }
                head = id;
                if reword {
                    let Some(edited) = amend(ctx, head, None)? else { return Ok(ExitStatus::Failure) };
                    head = edited;
                } else if !picks.as_slice().is_empty() {
                    reload_from = planned;
                }
                mapped(ctx, &mut rewritten, head)?;
                continue;
            }
            if let Outcome::Commit(id, _) = pick.commit {
                let verb: &[u8] = if editing {
                    b" (edit): "
                } else if reword {
                    b" (reword): "
                } else if pick.mode == fold::Mode::PartialSquash {
                    b" (squash): "
                } else if pick.mode != fold::Mode::Pick {
                    b" (fixup): "
                } else {
                    b" (pick): "
                };
                let log = [request.action, verb, title].concat();
                let previous = head;
                advance_head(ctx, refs, head, id, &log)?;
                head = id;
                if request.commit_hook {
                    ctx.hook(Hook::PostCommit)?;
                    let actual = refs
                        .resolve(RefName::new(b"HEAD")?)?
                        .id
                        .ok_or_else(|| Error::invalid("missing HEAD after hook"))?;
                    head = actual;
                }
                if matches!(pick.mode, fold::Mode::Fixup | fold::Mode::Replace | fold::Mode::PartialSquash) {
                    notes.amended(ctx, refs, objects, format!("{previous} {id}\n").as_bytes());
                }
                state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", None)?;
                if prepared || matches!(pick.mode, fold::Mode::Pick | fold::Mode::Reword) {
                    state::discard(ctx, "MERGE_MSG")?;
                }
                if request.commit_hook {
                    check_checkout(refs, b"HEAD", head)?;
                    checkpoint.check(ctx, refs, &labels, &updates, "pick commit")?;
                }
                if reword {
                    let Some(id) = amend(ctx, head, None)? else { return Ok(ExitStatus::Failure) };
                    head = id;
                    if !graph_edit {
                        Self::relink(picks.as_mut_slice(), head)?;
                    }
                } else if request.commit_hook {
                    reload_from = Some(if next_folds { id } else { planned.unwrap_or(id) });
                }
                if editing {
                    return stop(ctx, head, &rewritten);
                }
            } else {
                state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", None)?;
                state::finish_merge(ctx, refs)?;
                eprintln!(
                    "dropping {} {} -- patch contents already upstream",
                    pick.source,
                    String::from_utf8_lossy(title)
                );
            }
            mapped(ctx, &mut rewritten, head)?;
        }
        checkpoint.check(ctx, refs, &labels, &updates, "rebase")?;
        finish_branch(ctx, refs, request.action, branch, original, onto, head)?;
        if let Some(diff) = &request.verbose {
            let old = revision::tree(objects, original, &mut Vec::new())?;
            let new = revision::tree(objects, head, &mut Vec::new())?;
            let mut summary = Vec::new();
            diff.render(objects, machine.minimum, Some(old), new, &mut summary).map_err(|err| match err.reason() {
                fori_core::Reason::Unsupported(reason) => {
                    Error::invalid(format!("cannot show rebase diffstat: {reason}"))
                }
                _ => err,
            })?;
            ctx.out.write_all(&summary).map_err(crate::output_error)?;
        }
        if !rewritten.is_empty() {
            state::state(ctx, "rebase-merge/rewritten-list", &rewritten)?;
            // Git runs notes copy before post-rewrite; a failing notes
            // transaction does not undo the already completed rebase.
            if let Err(error) = notes.publish(ctx, refs, objects, &rewritten, "Notes added by 'git notes copy'") {
                eprintln!("error: {error}");
            }
            let _ = ctx.hook(Hook::Rebased(&rewritten));
            check_checkout(refs, branch, head)?;
        }
        checkpoint.check(ctx, refs, &labels, &updates, "rebase publication").inspect_err(|_| {
            eprintln!("hint: Rebase updated HEAD. Inspect the journal and refs before recovery; do not replay the completed commits.");
        })?;
        if let Some(Receipt { id, .. }) = saved {
            let restore = merge::restore::Restore::plan(ctx, objects, id, self.end.tree)?;
            check_saved(ctx, false, saved)?;
            check_restore(ctx, refs, branch, head)?;
            restore.apply(ctx, objects, refs)?;
        }
        let Some(updated) = updates.finish(ctx, refs, (branch, head), request.quiet)? else {
            return Ok(ExitStatus::Failure);
        };
        updates.check(ctx)?;
        check_saved(ctx, false, saved)?;
        // Recheck ownership after retirement pins the inventory.
        let dir = ctx.repo.layout.git_dir.join("rebase-merge");
        if let Err(error) = state::retire_rebase_with(&dir, saved.map(|s| s.id), || {
            checkpoint.check(ctx, refs, &labels, &updates, "rebase cleanup")?;
            check_checkout(refs, branch, head)?;
            check_saved(ctx, false, saved)
        }) {
            // The branch is already published. Retrying the pick or aborting can undo it.
            eprintln!("fatal: {error}");
            if ctx.repo.layout.git_dir.join("rebase-merge").is_dir() {
                eprintln!(
                    "hint: Rebase updated HEAD, but cleanup failed. Check for active writers and verify HEAD before running 'git rebase --quit' to keep the current checkout."
                );
            }
            return Ok(ExitStatus::Fatal);
        }
        labels.finish(ctx, refs)
            .and_then(|()| updates.check_published(refs, &updated))
            .and_then(|()| check_checkout(refs, branch, head))
            .inspect_err(|_| {
                eprintln!("hint: The rebase journal is already retired. Verify the checkout and refs; do not replay the commits.");
            })?;
        if !request.quiet {
            eprintln!("Successfully rebased and updated {}.", String::from_utf8_lossy(branch));
            updates::report(&updated, &[]);
        }
        Ok(ExitStatus::Success)
    }
}
