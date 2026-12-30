//! A replay step always starts from an observed tip. Only a successful
//! publication can produce the starting tip for the next step.
mod message;
mod plan;
mod promised;
pub(crate) mod rebase;
mod record;
mod resolution;
pub(crate) use resolution::{merge as continue_merge, merge_parents};
mod resume;
mod strategy;
mod todo;

use crate::{
    Context, ExitStatus,
    commit::Cleanup,
    effects::{refs, sequence as state},
    merge, revision,
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_refs::{RefName, RefStore};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Pick,
    Revert,
}
impl Action {
    fn command(self) -> &'static str {
        match self {
            Self::Pick => "cherry-pick",
            Self::Revert => "revert",
        }
    }
    fn head(self) -> &'static [u8] {
        match self {
            Self::Pick => b"CHERRY_PICK_HEAD",
            Self::Revert => b"REVERT_HEAD",
        }
    }
    fn verb(self) -> &'static str {
        match self {
            Self::Pick => "pick",
            Self::Revert => "revert",
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Redundant {
    #[default]
    Stop,
    Drop,
    Keep,
}

#[derive(Default)]
struct Options {
    strategy: strategy::Strategy,
    drop_redundant: bool,
    keep_redundant: bool,
    empty_message: bool,
    cleanup: Option<Cleanup>,
    signoff: bool,
    author_date: bool,
    ignore_date: bool,
    signing: Option<Vec<u8>>,
    mail: bool,
    patch: Vec<OsString>,
    rerere_auto: Option<bool>,
    no_commit: bool,
    forward: bool,
    origin: bool,
    reference: bool,
    mainline: Option<usize>,
    edit: Option<bool>,
    allow_empty: bool,
}

impl Options {
    fn switch(&mut self, action: Action, name: &[u8]) -> bool {
        match name {
            b"no-commit" => self.no_commit = true,
            b"commit" | b"no-no-commit" => self.no_commit = false,
            b"no-mainline" => self.mainline = None,
            b"no-gpg-sign" => self.signing = None,
            b"signoff" | b"no-signoff" => self.signoff = name == b"signoff",
            b"edit" | b"no-edit" => self.edit = Some(name == b"edit"),
            b"rerere-autoupdate" | b"no-rerere-autoupdate" => self.rerere_auto = Some(name == b"rerere-autoupdate"),
            b"reference" | b"no-reference" if action == Action::Revert => self.reference = name == b"reference",
            b"ff" | b"no-ff" if action == Action::Pick => self.forward = name == b"ff",
            b"allow-empty" | b"no-allow-empty" if action == Action::Pick => self.allow_empty = name == b"allow-empty",
            b"allow-empty-message" | b"no-allow-empty-message" if action == Action::Pick => {
                self.empty_message = name == b"allow-empty-message";
            }
            b"keep-redundant-commits" | b"no-keep-redundant-commits" if action == Action::Pick => {
                self.keep_redundant = name == b"keep-redundant-commits";
            }
            _ => return false,
        }
        true
    }

    fn mainline(&mut self, value: Option<&[u8]>, flag: &str) -> bool {
        let Some(value) = value else {
            eprintln!("error: {flag} requires a value");
            return false;
        };
        // Like strtol in builtin/revert.c, accept leading space and a positive sign, but no trailing bytes.
        let value = value.trim_ascii_start();
        let digits = value.strip_prefix(b"+").unwrap_or(value);
        let Some(n) = revision::number(digits).ok().filter(|&n| n > 0 && i32::try_from(n).is_ok()) else {
            eprintln!("error: option `mainline' expects a number greater than zero");
            return false;
        };
        self.mainline = Some(n);
        true
    }

    fn check_message(&self, ctx: &Context<'_>) -> Result<()> {
        if self.cleanup == Some(Cleanup::Scissors) && crate::config::editor::comment(ctx)? != b"#" {
            return Err(Error::unsupported("replay scissors with custom comment"));
        }
        if self.edit == Some(true) && !self.no_commit {
            let mode = edited_cleanup(ctx)?;
            if (!self.reference || mode == Cleanup::Scissors) && crate::config::editor::comment(ctx)? != b"#" {
                return Err(Error::unsupported("replay editor configuration"));
            }
            ctx.repo.config.boolean("commit.status", true)?;
        } else if self.cleanup == Some(Cleanup::Strip) {
            crate::config::editor::comment(ctx)?;
        }
        Ok(())
    }

    fn check_forward(&self, action: Action) -> Result<()> {
        if self.forward {
            for (set, flag) in [
                (action != Action::Pick, "revert"),
                (self.signoff, "--signoff"),
                (self.no_commit, "--no-commit"),
                (self.origin, "-x"),
                (self.edit == Some(true), "--edit"),
            ] {
                if set {
                    return Err(Error::invalid(format!("cherry-pick: {flag} cannot be used with --ff")));
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn cherry_pick(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(ctx, args, Action::Pick)
}
pub(crate) fn revert(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(ctx, args, Action::Revert)
}
fn dispatch(ctx: &mut Context<'_>, args: &[OsString], action: Action) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => run::<Sha1>(ctx, args, action),
        Format::Sha256 => run::<Sha256>(ctx, args, action),
    }
    .inspect_err(|e| recovery(e, action.command(), args))
}

// Ref publication follows checkout. Refuse an already locked destination
// before resetting a staged resolution, without treating any lock as ours.
pub(crate) fn check_reset_locks(ctx: &Context<'_>, branch: &[u8]) -> Result<()> {
    check_checkout_locks(ctx, branch)?;
    let layout = &ctx.repo.layout;
    if layout.ref_storage == fori_repo::RefStorage::Files {
        check_locks([layout.git_dir.join("CHERRY_PICK_HEAD.lock"), layout.git_dir.join("REVERT_HEAD.lock")])?;
    }
    Ok(())
}

fn check_checkout_locks(ctx: &Context<'_>, branch: &[u8]) -> Result<()> {
    let layout = &ctx.repo.layout;
    let mut paths = vec![layout.index_file.with_added_extension("lock")];
    if layout.ref_storage == fori_repo::RefStorage::Reftable {
        paths.push(layout.common_dir.join("reftable/tables.list.lock"));
        paths.push(layout.git_dir.join("reftable/tables.list.lock"));
    } else {
        paths.push(layout.git_dir.join("HEAD.lock"));
        if branch.starts_with(b"refs/heads/") {
            paths.push(layout.common_dir.join(std::ffi::OsStr::from_bytes(branch)).with_added_extension("lock"));
        }
    }
    check_locks(paths)
}

// A stopped replay clears the previous merge state even if the next pick is clean.
// A lock discovered after reset or commit is too late to preserve the resolution.
fn check_replay_locks(ctx: &Context<'_>) -> Result<()> {
    let layout = &ctx.repo.layout;
    let files = ["MERGE_MSG.lock", "MERGE_LABELS.lock", "MERGE_HEAD.lock", "MERGE_MODE.lock"];
    let auto = (layout.ref_storage == fori_repo::RefStorage::Files).then_some("AUTO_MERGE.lock");
    check_locks(files.into_iter().chain(auto).map(|name| layout.git_dir.join(name)))
}

pub(crate) fn check_locks(paths: impl IntoIterator<Item = std::path::PathBuf>) -> Result<()> {
    for path in paths {
        match path.symlink_metadata() {
            Ok(_) => return Err(fori_core::Reason::Locked(path).into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(Error::io("inspect recovery lock", path, e)),
        }
    }
    Ok(())
}

pub(crate) fn recovery(error: &Error, command: &str, args: &[OsString]) {
    if let fori_core::Reason::Locked(path) = error.reason()
        && let Some(arg) = args
            .iter()
            .find(|a| matches!(a.as_bytes(), b"--continue" | b"--abort" | b"--skip" | b"--quit" | b"--edit-todo"))
    {
        eprintln!(
            "hint: Before retrying 'git {command} {}', check for active writers. Move '{}' aside only if stale.",
            arg.to_string_lossy(),
            path.display()
        );
    }
}

struct Replay<'a, H: HashKind> {
    objects: &'a ObjectStore<H>,
    refs: &'a dyn RefStore<H>,
    action: Action,
    opts: Options,
    minimum: usize,
    strategy: fori_diff::merge::Options<'static>,
    rerere: bool,
}
impl<H: HashKind> Replay<'_, H> {
    // An ID-only lease also accepts a different branch pointing at the same commit.
    fn check_head(&self, checkout: &[u8], tip: Id<H>) -> Result<()> {
        let head = self.refs.resolve(RefName::new(b"HEAD")?)?;
        if head.name != checkout || head.id != (!tip.is_null()).then_some(tip) {
            return Err(Error::invalid("HEAD changed during replay; inspect the checkout before recovery"));
        }
        Ok(())
    }
}

struct Ready<H: HashKind> {
    tip: Id<H>,
    tree: Id<H>,
}
#[must_use]
enum Progress<H: HashKind> {
    Advanced(Ready<H>),
    Stopped,
}

// An edited replay uses the commit editor's configuration, not the sequencer's --cleanup.
fn edited_cleanup(ctx: &Context<'_>) -> Result<Cleanup> {
    Cleanup::parse(ctx.repo.config.get("commit.cleanup").unwrap_or(b"default"), true)
}

fn configured_cleanup(ctx: &Context<'_>) -> Option<Cleanup> {
    let value = ctx.repo.config.get("commit.cleanup")?;
    if value != b"default"
        && let Ok(mode) = Cleanup::parse(value, true)
    {
        return Some(mode);
    }
    eprintln!("warning: invalid commit message cleanup mode '{}'", String::from_utf8_lossy(value));
    None
}

fn run<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString], action: Action) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let refs = refs::store::<H>(ctx)?;
    let git = &ctx.repo.layout.git_dir;
    if let [arg] = args
        && arg == "--quit"
    {
        return todo::quit(ctx, &*refs);
    }
    if !matches!(args, [arg] if arg == "--abort") {
        record::summary_options(ctx)?;
    }
    if let [arg] = args {
        let control = match arg.as_bytes() {
            b"--skip" => Some(resume::Control::Skip),
            b"--abort" => Some(resume::Control::Abort),
            b"--continue" => Some(resume::Control::Continue),
            _ => None,
        };
        if let Some(control) = control {
            return resume::run(ctx, &objects, &*refs, action, control);
        }
    }
    if git.join("sequencer").exists()
        || resume::parent_busy(git)?
        || git.join("MERGE_HEAD").exists()
        || git.join("CHERRY_PICK_HEAD").exists()
        || git.join("REVERT_HEAD").exists()
    {
        return Err(Error::unsupported("replay in progress"));
    }
    let config = &ctx.repo.config;
    if config.get("i18n.commitencoding").is_some() {
        return Err(Error::unsupported("replay configuration"));
    }
    let mut opts = Options {
        reference: action == Action::Revert && config.boolean("revert.reference", false)?,
        cleanup: configured_cleanup(ctx),
        signing: config.boolean("commit.gpgsign", false)?.then(Vec::new),
        ..Default::default()
    };
    let mut args = args.iter().map(|arg| arg.as_bytes());
    let mut names = Vec::new();
    let mut stdin_at = None;
    let mut walk = fori_history::Options::default();
    let mut reverse = false;
    let mut empty = Redundant::Stop;
    let mut cleanup = None;
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                names.extend(args);
                break;
            }
            b"--stdin" => {
                if stdin_at.replace(names.len()).is_some() {
                    return Err(Error::invalid("--stdin given twice?"));
                }
            }
            b"--reverse" => reverse = !reverse,
            _ if todo::pseudo(arg) => names.push(arg),
            b"--first-parent" => walk.first_parent = true,
            b"--exclude-first-parent-only" => walk.exclude_first_parent = true,
            b"--date-order" => walk.order = fori_history::Order::Date,
            b"--author-date-order" => walk.order = fori_history::Order::AuthorDate,
            b"--topo-order" => walk.order = fori_history::Order::Topo,
            _ if matches!(arg, b"--max-count" | [b'-', b'0'..=b'9', ..]) || arg.starts_with(b"--max-count=") => {
                crate::rev_list::walk_limit(&mut walk, arg, &mut args)?;
                // A count enables traversal at this position; a later --no-walk can undo it.
                names.push(b"--do-walk");
            }
            _ if arg.starts_with(b"--no-walk=") => {
                eprintln!("error: invalid argument to --no-walk");
                return Ok(ExitStatus::Usage);
            }
            _ if arg.starts_with(b"--skip=") => {
                eprintln!("error: option `skip' takes no value");
                return Ok(ExitStatus::Usage);
            }
            // The remaining revision filters take inline values, never the next commit.
            _ if arg.starts_with(b"--") && crate::rev_list::walk_limit(&mut walk, arg, &mut std::iter::empty())? => {}
            _ if let Some(option) = arg.strip_prefix(b"--")
                && let Some(name) = option.split(|&b| b == b'=').next()
                && opts.switch(action, name) =>
            {
                if name.len() != option.len() {
                    let name = if name == b"commit" { b"no-no-commit".as_slice() } else { name };
                    eprintln!("error: option `{}' takes no value", String::from_utf8_lossy(name));
                    return Ok(ExitStatus::Usage);
                }
            }
            b"--gpg-sign" => opts.signing = Some(Vec::new()),
            _ if let Some(key) = arg.strip_prefix(b"--gpg-sign=") => {
                opts.signing = Some(key.to_vec());
            }
            b"--no-cleanup" => cleanup = None,
            _ if arg == b"--cleanup" || arg.starts_with(b"--cleanup=") => {
                cleanup = arg.strip_prefix(b"--cleanup=").or_else(|| args.next());
                if cleanup.is_none() {
                    eprintln!("error: option `cleanup' requires a value");
                    return Ok(ExitStatus::Usage);
                }
            }
            _ if action == Action::Pick && (arg == b"--no-empty" || arg.starts_with(b"--no-empty=")) => {
                return crate::help::usage_error(b"cherry-pick");
            }
            _ if action == Action::Pick && (arg == b"--empty" || arg.starts_with(b"--empty=")) => {
                empty = match arg.strip_prefix(b"--empty=").or_else(|| args.next()) {
                    Some(b"keep") => Redundant::Keep,
                    Some(b"drop") => Redundant::Drop,
                    Some(b"stop") => Redundant::Stop,
                    Some(value) => {
                        eprintln!("error: invalid value for '--empty': '{}'", String::from_utf8_lossy(value));
                        return Ok(ExitStatus::Usage);
                    }
                    None => {
                        eprintln!("error: option `empty' requires a value");
                        return Ok(ExitStatus::Usage);
                    }
                };
            }
            _ if arg.starts_with(b"-m") || arg == b"--mainline" || arg.starts_with(b"--mainline=") => {
                let value = match arg {
                    b"-m" | b"--mainline" => args.next(),
                    _ => arg.strip_prefix(b"-m").or_else(|| arg.strip_prefix(b"--mainline=")),
                };
                let flag = if arg == b"-m" { "switch `m'" } else { "option `mainline'" };
                if !opts.mainline(value, flag) {
                    return Ok(ExitStatus::Usage);
                }
            }
            [b'-', flags @ ..] if !flags.is_empty() && !flags.starts_with(b"-") => {
                for (i, &flag) in flags.iter().enumerate() {
                    let tail = &flags[i + 1..];
                    match flag {
                        b'n' => opts.no_commit = true,
                        b'e' => opts.edit = Some(true),
                        b's' => opts.signoff = true,
                        b'r' => (),
                        b'x' if action == Action::Pick => opts.origin = true,
                        // A value-taking switch owns the entire suffix. Only -S has an optional value.
                        b'S' => {
                            opts.signing = Some(tail.to_vec());
                            break;
                        }
                        b'm' | b'X' => {
                            let value = if tail.is_empty() { args.next() } else { Some(tail) };
                            if flag == b'm' {
                                if !opts.mainline(value, "switch `m'") {
                                    return Ok(ExitStatus::Usage);
                                }
                            } else if let Some(value) = value {
                                opts.strategy.push(value)?;
                            } else {
                                eprintln!("error: switch `X' requires a value");
                                return Ok(ExitStatus::Usage);
                            }
                            break;
                        }
                        _ => return Err(Error::unsupported("replay option")),
                    }
                }
            }
            _ if opts.strategy.parse(arg, &mut args)? => {}
            b"-" if names.is_empty() => names.push(b"@{-1}"),
            _ if arg.starts_with(b"-") => return Err(Error::unsupported("replay option")),
            _ => names.push(arg),
        }
    }
    if let Some(key) = &opts.signing
        && (key.trim_ascii() != key
            || key.iter().any(|c| matches!(c, b'\n' | b'\r' | b'\t' | b'"' | b'#' | b';' | b'\\'))
            || opts.strategy.specified())
    {
        return Err(Error::unsupported("replay signing option encoding or strategy"));
    }
    if let Some(value) = cleanup {
        opts.cleanup = Some(Cleanup::parse(value, true)?);
    }
    opts.check_message(ctx)?;
    if opts.rerere_auto == Some(true) {
        crate::working::check_write_config(ctx)?;
    }
    // Git saves both flags when the legacy keep switch accompanies --empty=drop.
    opts.drop_redundant = empty == Redundant::Drop;
    opts.keep_redundant |= empty == Redundant::Keep;
    opts.allow_empty |= opts.keep_redundant;
    opts.check_forward(action)?;
    let mut input = Vec::new();
    if let Some(at) = stdin_at {
        // The shared reader isolates stdin's --not state from the command line.
        let inverted = names[..at].iter().filter(|&&name| name == b"--not").count() % 2 != 0;
        if inverted {
            input.push(OsString::from("--not"));
        }
        let paths = crate::rev_list::input::read(ctx, &mut input)?;
        if !paths.is_empty() || input.iter().any(|s| s.as_bytes().starts_with(b"-") && !todo::pseudo(s.as_bytes())) {
            return Err(Error::unsupported("replay stdin paths or revision options"));
        }
        names.splice(at..at, input.iter().skip(usize::from(inverted)).map(|s| s.as_bytes()));
    }
    let head = refs.resolve(RefName::new(b"HEAD")?)?;
    let machine = Replay {
        objects: &objects,
        refs: &*refs,
        action,
        strategy: opts.strategy.configure(merge::settings(config)?),
        opts,
        minimum: revision::minimum(config, &objects)?,
        rerere: crate::rerere::enabled(ctx)?,
    };
    let todo = todo::plan(ctx, &machine, &names, walk, reverse)?;
    todo::execute(ctx, machine, head, todo)
}

impl<H: HashKind> Ready<H> {
    fn step(
        self,
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        checkout: &[u8],
        id: Id<H>,
        prepared: todo::Step<H>,
    ) -> Result<Progress<H>> {
        let objects = machine.objects;
        let todo::Step { plan, author, initial, title, .. } = prepared;
        let plan::Prepared { merged, ancestor, label, text, output, .. } = plan;
        let clean = merged.plan.clean();
        let commit = clean && !machine.opts.no_commit;
        let keep = if initial { machine.opts.allow_empty } else { machine.opts.keep_redundant };
        let drop = commit && self.tree == merged.root && !initial && !keep && machine.opts.drop_redundant;
        let markers = record::Pending::<H>::markers(ctx, commit && machine.opts.edit == Some(true), drop)?;
        if !merge::checkout::installed(ctx, objects, self.tree, &merged, [&ancestor, b"HEAD", &label])? {
            // A refused checkout is a failed strategy, not a published conflict.
            return Err(Error::invalid(format!("{} failed", machine.action.command())));
        }
        ctx.out.write_all(&output).map_err(crate::output_error)?;
        machine.check_head(checkout, self.tip)?;
        let stamp = state::write_merge_message(ctx, &text)?;
        if match machine.action {
            Action::Pick => !machine.opts.no_commit,
            Action::Revert => machine.opts.no_commit || !clean,
        } {
            state::set_operation(ctx, objects, machine.refs, machine.action.head(), id)?;
            machine.check_head(checkout, self.tip)?;
        }
        if !clean {
            merge::submodule_advice(&merged.plan, &ctx.repo.config)?;
            let hex = id.hex();
            let short = revision::abbreviated(objects, id, &hex, machine.minimum)?;
            message::advice(ctx, machine, short, &title)?;
            if machine.rerere {
                crate::rerere::record_with::<H>(ctx, machine.opts.rerere_auto)?;
            }
            return Ok(Progress::Stopped);
        }
        if machine.opts.no_commit {
            return Ok(Progress::Advanced(Self { tip: self.tip, tree: merged.root }));
        }
        let pending = record::Pending { checkout, source: id, tree: merged.root, stamp, markers, text };
        if self.tree == merged.root {
            if drop {
                pending.drop_redundant(ctx, machine, self.tip)?;
                eprintln!("dropping {id} {} -- patch contents already upstream", String::from_utf8_lossy(&title));
                return Ok(Progress::Advanced(self));
            }
            if !keep {
                record::empty(ctx, machine, id, &pending.text)?;
                return Ok(Progress::Stopped);
            }
        }
        record::commit(ctx, machine, self, pending, author)
    }
}
