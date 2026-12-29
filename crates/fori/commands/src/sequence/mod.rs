//! A replay step always starts from an observed tip. Only a successful
//! publication can produce the starting tip for the next step.
mod message;
mod plan;
pub(crate) mod rebase;
mod record;
mod resolution;
pub(crate) use resolution::merge as continue_merge;
mod resume;
mod strategy;
mod todo;

use crate::{
    Context, ExitStatus,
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
    redundant: Redundant,
    empty_message: bool,
    scissors: bool,
    no_commit: bool,
    origin: bool,
    mainline: Option<usize>,
    edit: Option<bool>,
    allow_empty: bool,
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
struct Ready<H: HashKind> {
    tip: Id<H>,
    tree: Id<H>,
}
#[must_use]
enum Progress<H: HashKind> {
    Advanced(Ready<H>),
    Stopped,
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
        || git.join("rebase-merge").exists()
        || git.join("MERGE_HEAD").exists()
        || git.join("CHERRY_PICK_HEAD").exists()
        || git.join("REVERT_HEAD").exists()
    {
        return Err(Error::unsupported("replay in progress"));
    }
    let config = &ctx.repo.config;
    if config.boolean("commit.gpgsign", false)?
        || config.get("i18n.commitencoding").is_some()
        || (action == Action::Revert && config.boolean("revert.reference", false)?)
    {
        return Err(Error::unsupported("replay configuration"));
    }
    let mut opts = Options { scissors: config.get("commit.cleanup") == Some(b"scissors"), ..Default::default() };
    let mut args = args.iter().map(|arg| arg.as_bytes());
    let mut names = Vec::new();
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                names.extend(args);
                break;
            }
            b"-n" | b"--no-commit" => opts.no_commit = true,
            b"-x" if action == Action::Pick => opts.origin = true,
            b"-e" | b"--edit" => opts.edit = Some(true),
            b"--no-edit" => opts.edit = Some(false),
            b"--cleanup=scissors" => opts.scissors = true,
            b"--cleanup" => {
                if args.next() != Some(b"scissors") {
                    return Err(Error::unsupported("replay cleanup mode"));
                }
                opts.scissors = true;
            }
            b"--allow-empty" if action == Action::Pick => opts.allow_empty = true,
            b"--allow-empty-message" if action == Action::Pick => opts.empty_message = true,
            b"--empty=keep" | b"--keep-redundant-commits" if action == Action::Pick => opts.redundant = Redundant::Keep,
            b"--empty=drop" if action == Action::Pick => opts.redundant = Redundant::Drop,
            b"--empty=stop" if action == Action::Pick => opts.redundant = Redundant::Stop,
            b"-m" | b"--mainline" => {
                opts.mainline = Some(revision::number(args.next().ok_or_else(|| Error::invalid("missing mainline"))?)?)
            }
            _ if opts.strategy.parse(arg, &mut args)? => {}
            _ if arg.starts_with(b"-") => return Err(Error::unsupported("replay option")),
            _ => names.push(arg),
        }
    }
    if opts.scissors && (opts.edit == Some(true) || crate::config::editor::comment(ctx)? != b"#") {
        return Err(Error::unsupported("replay scissors with editor or custom comment"));
    }
    if opts.edit == Some(true) && !opts.no_commit {
        if config.get("commit.cleanup").is_some() || crate::config::editor::comment(ctx)? != b"#" {
            return Err(Error::unsupported("replay editor configuration"));
        }
        config.boolean("commit.status", true)?;
    }
    opts.allow_empty |= opts.redundant == Redundant::Keep;
    let tip =
        refs.resolve(RefName::new(b"HEAD")?)?.id.ok_or_else(|| Error::unsupported("replay onto unborn branch"))?;
    let machine = Replay {
        objects: &objects,
        refs: &*refs,
        action,
        strategy: opts.strategy.configure(merge::settings(config)?),
        opts,
        minimum: revision::minimum(config, &objects)?,
        rerere: crate::rerere::enabled(ctx)?,
    };
    let todo = todo::plan(ctx, &machine, &names)?;
    todo::execute(ctx, &machine, tip, todo)
}

impl<H: HashKind> Ready<H> {
    fn step(
        self,
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        id: Id<H>,
        prepared: todo::Step<H>,
    ) -> Result<Progress<H>> {
        let objects = machine.objects;
        let todo::Step { plan, author, initial, title } = prepared;
        let plan::Prepared { merged, ancestor, label, text, output, .. } = plan;
        let clean = merged.plan.clean();
        if !merge::checkout::installed(ctx, objects, self.tree, &merged, [&ancestor, b"HEAD", &label])? {
            // A refused checkout is a failed strategy, not a published conflict.
            return Err(Error::invalid(format!("{} failed", machine.action.command())));
        }
        ctx.out.write_all(&output).map_err(crate::output_error)?;
        state::state(ctx, "MERGE_MSG", &text)?;
        if match machine.action {
            Action::Pick => !machine.opts.no_commit,
            Action::Revert => machine.opts.no_commit || !clean,
        } {
            state::operation_head(ctx, machine.refs, machine.action.head(), Some(id))?;
        }
        if !clean {
            let hex = id.hex();
            let short = revision::abbreviated(objects, id, &hex, machine.minimum)?;
            message::advice(ctx, machine, short, &title)?;
            if machine.rerere {
                crate::rerere::record::<H>(ctx)?;
            }
            return Ok(Progress::Stopped);
        }
        if machine.opts.no_commit {
            return Ok(Progress::Advanced(Self { tip: self.tip, tree: merged.root }));
        }
        if self.tree == merged.root {
            if !initial && machine.opts.redundant == Redundant::Drop {
                state::operation_head(ctx, machine.refs, b"CHERRY_PICK_HEAD", None)?;
                state::finish_merge(ctx, machine.refs)?;
                eprintln!("dropping {id} {} -- patch contents already upstream", String::from_utf8_lossy(&title));
                return Ok(Progress::Advanced(self));
            }
            if !(if initial { machine.opts.allow_empty } else { machine.opts.redundant == Redundant::Keep }) {
                record::empty(ctx, machine, id, &text)?;
                return Ok(Progress::Stopped);
            }
        }
        record::commit(ctx, machine, self, merged.root, id, author, text)
    }
}
