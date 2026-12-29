mod letter;
mod state;
use crate::{
    Context, ExitStatus,
    apply::MailPatch,
    effects::{refs, sequence},
    mail, output_error, revision,
    stage::{Snapshot, Store},
    working::{LockedIndex, Updates},
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};
use letter::Letter;
use state::State;
use std::{
    ffi::OsString,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
};

#[derive(Clone, Copy, PartialEq, Default)]
enum Action {
    #[default]
    Start,
    Continue,
    Skip,
    Abort,
    Quit,
    Show(bool),
}
#[derive(Default)]
struct Options<'a> {
    action: Action,
    quiet: bool,
    files: Vec<&'a OsString>,
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let action = match arg.as_bytes() {
            b"--continue" | b"--resolved" | b"-r" => Action::Continue,
            b"--skip" => Action::Skip,
            b"--abort" => Action::Abort,
            b"--quit" => Action::Quit,
            b"--show-current-patch" | b"--show-current-patch=raw" => Action::Show(false),
            b"--show-current-patch=diff" => Action::Show(true),
            b"--quiet" | b"-q" => {
                opts.quiet = true;
                continue;
            }
            b"--" => {
                opts.files.extend(args);
                break;
            }
            [b'-', _, ..] => return Err(Error::unsupported("am option")),
            _ => {
                opts.files.push(arg);
                continue;
            }
        };
        if opts.action != Action::Start {
            return Ok(ExitStatus::Usage);
        }
        opts.action = action;
    }
    if opts.action != Action::Start && !opts.files.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, opts),
        Format::Sha256 => execute::<Sha256>(ctx, opts),
    }
}
fn input(ctx: &Context<'_>, files: &[&OsString]) -> Result<Vec<Letter>> {
    if files.iter().any(|file| *file != "-" && ctx.cwd.join(file).is_dir()) {
        return Err(Error::unsupported("am maildir"));
    }
    let mut letters = Vec::new();
    let stdin = OsString::from("-");
    let default = [&stdin];
    for &file in if files.is_empty() { &default[..] } else { files } {
        let mut data = Vec::new();
        if file == "-" {
            io::stdin().lock().read_to_end(&mut data).map_err(|e| Error::io("read mail", "stdin", e))?;
        } else {
            let path = ctx.cwd.join(file);
            data = std::fs::read(&path).map_err(|e| Error::io("read mail", path, e))?;
        }
        for message in mail::messages(&data) {
            letters.push(Letter::parse(message)?);
        }
    }
    Ok(letters)
}
fn config(ctx: &Context<'_>) -> Result<()> {
    let cfg = &ctx.repo.config;
    if cfg.entries().any(|(_, key, _)| key.starts_with(b"am.") || key.starts_with(b"mailinfo."))
        || cfg.boolean("commit.gpgsign", false)?
        || cfg.get("i18n.commitencoding").is_some_and(|s| !s.eq_ignore_ascii_case(b"utf-8"))
    {
        return Err(Error::unsupported("am configuration"));
    }
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    for hook in ["applypatch-msg", "pre-applypatch", "post-applypatch"] {
        if hooks.find(hook).is_some() || hooks.configured(hook)?.next().is_some() {
            return Err(Error::unsupported("am hook"));
        }
    }
    crate::working::check_write_config(ctx)?;
    refs::log_policy(ctx)?;
    ctx.repo.config.committer()?;
    Ok(())
}
fn execute<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    ctx.root()?;
    let objects = ctx.objects::<H>()?;
    let refs = refs::store::<H>(ctx)?;
    let head = refs.resolve(RefName::new(b"HEAD")?)?.id;
    let current = State::find(ctx)?;
    let work_dir_advice = ctx.repo.config.boolean("advice.amworkdir", true)?;
    let conflict_advice = ctx.repo.config.boolean("advice.mergeconflict", true)?;
    let mut letters = Vec::new();
    if let Some(state) = &current {
        match opts.action {
            Action::Start => return Err(Error::invalid("previous am session still in progress")),
            Action::Show(diff) => {
                let data = if diff { state.patch()? } else { state.raw(state.next)? };
                ctx.out.write_all(&data).map_err(output_error)?;
                return Ok(ExitStatus::Success);
            }
            Action::Abort | Action::Quit => {
                if opts.action == Action::Abort && state.safe(head)? {
                    let original = refs.resolve(RefName::new(b"ORIG_HEAD")?)?.id;
                    let (Some(before), Some(after)) = (head, original) else {
                        return Err(Error::unsupported("abort am on unborn branch"));
                    };
                    let committer = ctx.repo.config.committer()?;
                    refs::log_policy(ctx)?;
                    restore(ctx, &objects, after)?;
                    let edit = Edit {
                        name: RefName::new(b"HEAD")?,
                        expected: Expected::Id(before),
                        change: Change::Set(after),
                        follow: Follow::Dereference,
                        message: b"am --abort",
                    };
                    refs::publish_as(ctx, refs.as_ref(), &[edit], &committer)?;
                }
                current.ok_or_else(|| Error::invalid("am state"))?.finish()?;
                return Ok(ExitStatus::Success);
            }
            Action::Continue | Action::Skip => config(ctx)?,
        }
        if !state.safe(head)? {
            return Err(Error::unsupported("am after moving HEAD"));
        }
        Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        for n in state.next..=state.last {
            let mut letter = Letter::parse(state.raw(n)?)?;
            if n == state.next && opts.action == Action::Continue {
                state.resume(&mut letter)?;
            }
            letters.push(letter);
        }
    } else {
        if opts.action != Action::Start {
            return Err(Error::invalid("Resolve operation not in progress, we are not resuming."));
        }
        // Refuse known hook, configuration and index limitations before
        // consuming a piped mbox. Resumes may have staged resolutions.
        config(ctx)?;
        let index = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if let Some(id) = head {
            let tree = revision::tree(&objects, id, &mut Vec::new())?;
            if !fori_diff::merge::staged_paths(&Store(&objects), tree, &index.index)?.is_empty() {
                return Err(Error::unsupported("am with staged changes"));
            }
        } else if index.index.slots().next().is_some() {
            return Err(Error::unsupported("am on nonempty unborn index"));
        }
        letters = input(ctx, &opts.files)?;
    }
    let mut steps = Vec::new();
    for (n, letter) in letters.iter().enumerate() {
        let patch =
            if n == 0 && current.is_some() { None } else { Some(MailPatch::check::<H>(ctx, &letter.info.patch)?) };
        steps.push((letter, patch));
    }
    let state = if let Some(state) = current {
        state
    } else {
        let state = State::begin(ctx, head, &letters, opts.quiet)?;
        sequence::operation_head(ctx, refs.as_ref(), b"ORIG_HEAD", head)?;
        state
    };
    let session = Session { state, head, objects: &objects, refs: refs.as_ref(), work_dir_advice, conflict_advice };
    session.play(ctx, steps, opts.action).map_err(|e| match e.reason() {
        Reason::Unsupported(_) => Error::invalid("repository changed during am"),
        _ => e,
    })
}
// A skip only restores paths. Unlike reset, neither operation replaces
// ORIG_HEAD or removes another sequencer's state.
fn restore<H: HashKind>(ctx: &Context<'_>, objects: &ObjectStore<H>, target: Id<H>) -> Result<()> {
    let tree = revision::tree(objects, target, &mut Vec::new())?;
    if !crate::switch::transition(
        ctx,
        objects,
        None,
        tree,
        (crate::switch::Operation::Merge, crate::switch::Ignored::Overwrite),
        true,
    )? {
        return Err(Error::invalid("failed to clean index"));
    }
    Ok(())
}
struct Session<'a, H: HashKind> {
    state: State,
    head: Option<Id<H>>,
    objects: &'a ObjectStore<H>,
    refs: &'a dyn RefStore<H>,
    work_dir_advice: bool,
    conflict_advice: bool,
}
impl<H: HashKind> Session<'_, H> {
    fn play(
        mut self,
        ctx: &mut Context<'_>,
        steps: Vec<(&Letter, Option<MailPatch<'_>>)>,
        action: Action,
    ) -> Result<ExitStatus> {
        for (letter, patch) in steps {
            if let Some(patch) = patch {
                self.state.prepare(ctx, letter)?;
                if !self.state.quiet {
                    ctx.line(&[b"Applying: ".as_slice(), letter.subject()].concat())?;
                }
                if patch.apply::<H>(ctx)? != ExitStatus::Success {
                    let failed = format!("Patch failed at {:04} ", self.state.next);
                    ctx.line(&[failed.as_bytes(), letter.subject()].concat())?;
                    // Advice from Git builtin/am.c:die_user_resolve and am_run.
                    if self.work_dir_advice {
                        eprintln!("hint: Use 'git am --show-current-patch=diff' to see the failed patch");
                    }
                    if self.conflict_advice {
                        eprintln!("hint: When you have resolved this problem, run \"git am --continue\".");
                        eprintln!("hint: If you prefer to skip this patch, run \"git am --skip\" instead.");
                        eprintln!("hint: To restore the original branch and stop patching, run \"git am --abort\".");
                        if ctx.repo.config.get("advice.mergeconflict").is_none() {
                            eprintln!(
                                "hint: Disable this message with \"git config set --global advice.mergeConflict false\""
                            );
                        }
                    }
                    return Ok(ExitStatus::Fatal);
                }
            } else if action == Action::Skip {
                let head = self.head.ok_or_else(|| Error::invalid("missing am head"))?;
                restore(ctx, self.objects, head)?;
                self.state.advance(ctx, self.head)?;
                continue;
            } else if !self.state.quiet {
                ctx.line(&[b"Applying: ".as_slice(), letter.subject()].concat())?;
            }
            self.record(ctx, letter)?;
            self.state.advance(ctx, self.head)?;
        }
        self.state.finish()?;
        Ok(ExitStatus::Success)
    }
    fn record(&mut self, ctx: &Context<'_>, letter: &Letter) -> Result<()> {
        let locked = LockedIndex::<H>::take(ctx)?;
        if locked.base().index.conflicts().next().is_some() {
            return Err(Error::invalid("unmerged paths"));
        }
        let updates = Updates::for_image(locked.base());
        let mut checked = locked.check(ctx, updates)?;
        let tree = checked.tree(ctx, self.objects)?;
        checked.refresh(ctx)?;
        if let Some(head) = self.head
            && revision::tree(self.objects, head, &mut Vec::new())? == tree
        {
            return Err(Error::invalid("No changes - did you forget to use 'git add'?"));
        }
        let committer = ctx.repo.config.committer()?;
        let mut bytes = format!("tree {tree}\n").into_bytes();
        if let Some(head) = self.head {
            bytes.extend_from_slice(format!("parent {head}\n").as_bytes());
        }
        for part in [b"author ".as_slice(), &letter.author, b"\ncommitter ", &committer, b"\n\n", &letter.message] {
            bytes.extend_from_slice(part);
        }
        let id = self.objects.write(ObjectKind::Commit, &bytes)?;
        let message = [b"am: ".as_slice(), letter.subject()].concat();
        let edit = Edit {
            name: RefName::new(b"HEAD")?,
            expected: self.head.map_or(Expected::Missing, Expected::Id),
            change: Change::Set(id),
            follow: Follow::Dereference,
            message: &message,
        };
        refs::publish_as(ctx, self.refs, &[edit], &committer)?;
        self.head = Some(id);
        Ok(())
    }
}
