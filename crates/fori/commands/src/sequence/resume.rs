use super::{Action, Options, Ready, Replay, todo};
use crate::{Context, ExitStatus, effects::sequence as state, merge, revision, stage};
use fori_core::{Error, HashKind, Id, Result};
use fori_odb::ObjectStore;
use fori_refs::{RefName, RefStore};
use std::{io::ErrorKind, path::Path};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Control {
    Abort,
    Skip,
    Continue,
}

pub(super) fn read(dir: &Path, file: &str) -> Result<Option<Vec<u8>>> {
    let path = dir.join(file);
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io("stat", path, e)),
        Ok(meta) if !meta.is_file() || meta.len() > 64 * 1024 * 1024 => Err(Error::invalid("invalid sequencer file")),
        Ok(_) => std::fs::read(&path).map(Some).map_err(|e| Error::io("read", path, e)),
    }
}

fn options(ctx: &Context<'_>, dir: &Path, signing: Option<Option<Vec<u8>>>) -> Result<Options> {
    let mut opts = Options {
        signing: match signing {
            Some(value) => value,
            None => ctx.repo.config.boolean("commit.gpgsign", false)?.then(Vec::new),
        },
        cleanup: super::configured_cleanup(ctx),
        ..Default::default()
    };
    let Some(raw) = read(dir, "opts")? else { return Ok(opts) };
    fori_repo::parse(&raw, |key, value| {
        let key = key.strip_prefix(b"options.").ok_or_else(|| Error::invalid("invalid sequencer options"))?;
        let value = value.ok_or_else(|| Error::invalid("missing sequencer option value"))?;
        match key {
            // The key saved when the sequence began wins over this command's option.
            b"gpg-sign" => opts.signing = Some(value.to_vec()),
            b"strategy" => opts.strategy.select(value)?,
            b"strategy-option" => opts.strategy.push(value)?,
            b"default-msg-cleanup" => opts.cleanup = Some(crate::commit::Cleanup::parse(value, true)?),
            b"mainline" => opts.mainline = Some(revision::number(value)?),
            _ => {
                let value = match value {
                    b"true" | b"1" => true,
                    b"false" | b"0" => false,
                    _ => return Err(Error::unsupported("sequencer option value")),
                };
                match key {
                    b"edit" => opts.edit = Some(value),
                    b"signoff" => opts.signoff = value,
                    b"allow-rerere-auto" => opts.rerere_auto = Some(value),
                    b"record-origin" => opts.origin = value,
                    b"allow-ff" => opts.forward = value,
                    b"no-commit" => opts.no_commit = value,
                    b"allow-empty" => opts.allow_empty = value,
                    b"allow-empty-message" => opts.empty_message = value,
                    b"drop-redundant-commits" => opts.drop_redundant = value,
                    b"keep-redundant-commits" => opts.keep_redundant = value,
                    _ => return Err(Error::unsupported("sequencer option")),
                }
            }
        }
        Ok(())
    })?;
    Ok(opts)
}

/// An interactive exec may run a separate replay and its recovery commands.
/// Do not mistake the parent rebase's own stopped pick for that child.
pub(super) fn parent_busy(git: &Path) -> Result<bool> {
    let dir = git.join("rebase-merge");
    if !dir.try_exists().map_err(|e| Error::io("stat", &dir, e))? {
        return Ok(false);
    }
    let done = read(&dir, "done")?.unwrap_or_default();
    let last = done.trim_ascii_end().rsplit(|&b| b == b'\n').next().unwrap_or_default();
    let command = last.trim_ascii_start().split(u8::is_ascii_whitespace).next();
    Ok(!matches!(command, Some(b"exec" | b"x" | b"break" | b"b")))
}

struct Stopped<H: HashKind> {
    checkout: Vec<u8>,
    tip: Id<H>,
    operation: Option<Id<H>>,
    start: Option<Id<H>>,
}
impl<H: HashKind> Stopped<H> {
    fn observe(ctx: &Context<'_>, refs: &dyn RefStore<H>, action: Action) -> Result<Self> {
        let git = &ctx.repo.layout.git_dir;
        if parent_busy(git)? || git.join("MERGE_HEAD").exists() || git.join("MERGE_AUTOSTASH").exists() {
            return Err(Error::unsupported("another operation in progress"));
        }
        let head = refs.resolve(RefName::new(b"HEAD")?)?;
        let operation = refs.resolve(RefName::new(action.head())?)?.id;
        let dir = git.join("sequencer");
        let start = if dir.try_exists().map_err(|e| Error::io("stat", &dir, e))? {
            if !dir.symlink_metadata().map_err(|e| Error::io("stat", &dir, e))?.is_dir() {
                return Err(Error::invalid("invalid sequencer directory"));
            }
            let raw = read(&dir, "head")?.ok_or_else(|| Error::corrupt("missing sequencer head"))?;
            Some(Id::<H>::parse(raw.trim_ascii_end())?)
        } else {
            None
        };
        Ok(Self { checkout: head.name, tip: head.id.unwrap_or_else(Id::null), operation, start })
    }

    // A torn rollback receipt cannot authorize a rewind. Continuing a pick doesn't need one.
    fn rollback_safe(&self, dir: &Path) -> Result<bool> {
        if self.start.is_none() {
            return Ok(true);
        }
        let expected = read(dir, "abort-safety")?.map(|v| Id::<H>::parse(v.trim_ascii_end())).transpose()?;
        Ok(expected == Some(self.tip))
    }

    fn reset(&self, ctx: &mut Context<'_>, machine: &Replay<'_, H>, target: Id<H>) -> Result<ExitStatus> {
        let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        merge::preflight::index(ctx, &image.index)?;
        let before = revision::tree(machine.objects, self.tip, &mut Vec::new())?;
        let after = revision::tree(machine.objects, target, &mut Vec::new())?;
        merge::preflight::target(ctx, machine.objects, before, after, None)?;
        machine.check_head(&self.checkout, self.tip)?;
        crate::reset::replay(ctx, self.tip, target, self.operation.map(|_| machine.action.head()))
    }
}

pub(super) fn run<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    refs: &dyn RefStore<H>,
    action: Action,
    control: Control,
    signing: Option<Option<Vec<u8>>>,
) -> Result<ExitStatus> {
    let dir = ctx.repo.layout.git_dir.join("sequencer");
    state::check_journal(&dir, (control == Control::Skip).then_some("todo.lock"))?;
    let mut stopped = Stopped::observe(ctx, refs, action)?;
    let tip = stopped.tip;
    let multiple = stopped.start.is_some();
    // A single --continue commits the pending operation, even via the other command.
    let mut action = action;
    if !multiple && control == Control::Continue && stopped.operation.is_none() {
        let alternate = match action {
            Action::Pick => Action::Revert,
            Action::Revert => Action::Pick,
        };
        stopped.operation = refs.resolve(RefName::new(alternate.head())?)?.id;
        if stopped.operation.is_some() {
            action = alternate;
        }
    }
    if !multiple && stopped.operation.is_none() {
        let operation = if control == Control::Skip { action.command() } else { "cherry-pick or revert" };
        eprintln!("error: no {operation} in progress");
        return Err(Error::invalid(format!("{} failed", action.command())));
    }
    if control == Control::Abort && stopped.start.unwrap_or(tip).is_null() {
        eprintln!("error: cannot abort from a branch yet to be born");
        return Err(Error::invalid(format!("{} failed", action.command())));
    }
    if tip.is_null() {
        if !multiple && control == Control::Skip {
            return crate::reset::replay(ctx, tip, tip, Some(action.head()));
        }
        return Err(Error::unsupported("replay onto unborn branch"));
    }
    super::check_reset_locks(ctx, &stopped.checkout)?;
    super::check_replay_locks(ctx)?;
    let opts = if multiple && control != Control::Abort { options(ctx, &dir, signing)? } else { Options::default() };
    opts.check_forward(action)?;
    if control != Control::Abort {
        opts.check_message(ctx)?;
    }
    if opts.rerere_auto == Some(true) {
        crate::working::check_write_config(ctx)?;
    }
    let mut machine = Replay {
        objects,
        refs,
        action,
        strategy: opts.strategy.configure(merge::settings(&ctx.repo.config)?),
        opts,
        minimum: revision::minimum(&ctx.repo.config, objects)?,
        rerere: crate::rerere::enabled(ctx)?,
    };
    if control == Control::Abort {
        if !stopped.rollback_safe(&dir)? {
            eprintln!("warning: You seem to have moved HEAD. Not rewinding, check your HEAD!");
        } else {
            let target = stopped.start.unwrap_or(tip);
            // Multi-pick rollback reports both the reset child's diagnostic
            // and the failure of its parent command. Keep the todo on error.
            let status = stopped.reset(ctx, &machine, target).map_err(|error| {
                if multiple && let fori_core::Reason::Invalid(message) = error.reason() {
                    Error::invalid(format!("{message}\nfatal: {} failed", action.command()))
                } else {
                    error
                }
            })?;
            if status != ExitStatus::Success {
                return Ok(status);
            }
        }
        if multiple {
            state::forget(ctx)?;
        }
        return Ok(ExitStatus::Success);
    }
    if control == Control::Skip && stopped.operation.is_none() && !stopped.rollback_safe(&dir)? {
        eprintln!("error: there is nothing to skip");
        if ctx.repo.config.boolean("advice.resolveconflict", true)? {
            eprintln!("hint: have you committed already?\nhint: try \"git {} --continue\"", action.command());
        }
        return Err(Error::invalid(format!("{} failed", action.command())));
    }
    let resolution = stopped.operation.filter(|_| control == Control::Continue);
    let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let (tree, pending) = if resolution.is_some() {
        super::plan::preview_index(ctx, objects, &image.index)?
    } else {
        (revision::tree(objects, tip, &mut Vec::new())?, Default::default())
    };
    // An empty resolution still prepares the commit draft, but cannot start the tail.
    let empty = resolution.is_some() && tree == revision::tree(objects, tip, &mut Vec::new())?;
    let mut inputs = None;
    let batch = if let Some(start) = stopped.start.filter(|_| !empty) {
        let text = read(&dir, "todo")?.ok_or_else(|| Error::corrupt("missing sequencer todo"))?;
        // The todo is published before checkout. A missing operation ref does
        // not by itself mean that the first entry was committed manually.
        if control == Control::Continue {
            if resolution.is_none() {
                let staged = super::plan::preview_index(ctx, objects, &image.index)?.0;
                if staged != tree {
                    return Err(Error::invalid(
                        "unfinished pick; save edits and check 'git status' before restarting the sequence",
                    ));
                }
            } else if start != tip && tree == revision::tree(objects, start, &mut Vec::new())? {
                return Err(Error::invalid("index matches the pre-sequence tree; check for an interrupted abort"));
            }
        }
        let verify = control == Control::Continue && resolution.is_none();
        let remaining =
            todo::remaining(ctx, &machine, text, stopped.operation, verify.then_some((start, tip, &image.index)))?;
        Some(todo::Batch::prepare(ctx, &machine, tree, pending, remaining, &mut inputs)?)
    } else {
        None
    };
    let installed;
    if let Some(inputs) = inputs {
        installed = inputs.install(ctx, objects)?;
        machine.objects = &installed;
    }
    if control == Control::Skip {
        let status = stopped.reset(ctx, &machine, tip)?;
        if status != ExitStatus::Success {
            return Ok(status);
        }
    }
    if resolution.is_none() && (multiple || control == Control::Continue) {
        let _ = state::refresh_replay(ctx, objects)?;
    }
    let tip = if let Some(id) = resolution {
        machine.check_head(&stopped.checkout, tip)?;
        if machine.opts.edit == Some(true) {
            // Like Git, hand a resolution that wants an editor to the ordinary commit.
            let status = crate::commit::run(ctx, &[])?;
            ctx.author_env = None;
            if status != ExitStatus::Success {
                return Ok(status);
            }
            let head = refs.resolve(RefName::new(b"HEAD")?)?;
            let next = head.id.ok_or_else(|| Error::invalid("missing HEAD"))?;
            let mut raw = Vec::new();
            objects.read(&next, &mut raw)?;
            let commit = fori_history::Commit::<H>::parse(&raw)?;
            if head.name != stopped.checkout || !commit.parents().eq([tip]) || commit.tree != tree {
                return Err(Error::invalid("HEAD changed during replay; inspect the checkout before recovery"));
            }
            next
        } else {
            let kind = super::resolution::Kind::Replay(action, id);
            let Some(next) = super::resolution::finish(ctx, objects, refs, kind, Ready { tip, tree })? else {
                return Ok(ExitStatus::Failure);
            };
            next
        }
    } else {
        tip
    };
    if let Some(batch) = batch {
        batch.publish(ctx, &machine, &stopped.checkout, Ready { tip, tree }, true)
    } else {
        Ok(ExitStatus::Success)
    }
}
