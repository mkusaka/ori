//! Rebase uses the pick planner. A run with no observers builds its full
//! chain of commit bodies before writing anything. The starting checkout
//! and the final tree, rather than every temporary tree, cross the index.
use super::{Action, Options, Ready, Replay, message, plan, record};
use crate::{
    Context, ExitStatus,
    effects::{refs, sequence as state},
    merge, ranges, revision, stage, switch,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_history::{Commit, Need, Page};
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, args),
        Format::Sha256 => execute::<Sha256>(ctx, args),
    }
}

struct Request<'a> {
    upstream: &'a [u8],
    onto: &'a [u8],
    signoff: bool,
    author_date: bool,
    quiet: bool,
    reapply: bool,
    force: bool,
}
fn parse<'a>(ctx: &Context<'_>, args: &'a [OsString]) -> Result<Request<'a>> {
    for key in ["rebase.autostash", "rebase.autosquash", "rebase.updaterefs", "rebase.stat", "commit.gpgsign"] {
        if ctx.repo.config.boolean(key, false)? {
            return Err(Error::unsupported("rebase configuration"));
        }
    }
    if ctx.repo.config.get("rebase.rebasemerges").is_some()
        || ctx.repo.config.get("i18n.commitencoding").is_some()
        || ctx.repo.config.get("rebase.backend").is_some_and(|s| s != b"merge")
    {
        return Err(Error::unsupported("rebase configuration"));
    }
    let mut args = args.iter().map(|s| s.as_bytes());
    let mut onto = None;
    let mut upstream = None;
    let mut signoff = false;
    let mut author_date = false;
    let mut quiet = false;
    let mut reapply = false;
    let mut force = false;
    while let Some(arg) = args.next() {
        match arg {
            b"--onto" => onto = Some(args.next().ok_or_else(|| Error::invalid("missing --onto argument"))?),
            b"--signoff" => signoff = true,
            b"--committer-date-is-author-date" => author_date = true,
            b"--reapply-cherry-picks" => reapply = true,
            b"-f" | b"--force-rebase" | b"--no-ff" => force = true,
            b"-q" | b"--quiet" => quiet = true,
            b"--merge" | b"-m" | b"--no-fork-point" => {}
            _ if arg.starts_with(b"--onto=") => onto = arg.strip_prefix(b"--onto="),
            _ if arg.starts_with(b"-") => return Err(Error::unsupported("rebase option")),
            _ if upstream.is_some() => return Err(Error::unsupported("rebase other branch")),
            _ => upstream = Some(arg),
        }
    }
    let upstream = upstream.ok_or_else(|| Error::unsupported("implicit rebase upstream"))?;
    Ok(Request {
        upstream,
        onto: onto.unwrap_or(upstream),
        signoff,
        author_date,
        quiet,
        reapply,
        force: force || signoff || author_date,
    })
}

mod continue_pick;
mod control;
mod journal;
use journal::{Journal, Pause};

enum Outcome<H: HashKind> {
    Commit(Id<H>, Vec<u8>),
    Drop,
    Conflict(Pause),
}
struct Pick<H: HashKind> {
    source: Id<H>,
    plan: plan::Prepared<H>,
    commit: Outcome<H>,
}
struct Original<'a, H: HashKind> {
    before: Ready<H>,
    branch: &'a [u8],
}
struct Chain<H: HashKind> {
    pending: fori_diff::merge::Plan<H>,
    picks: Vec<Pick<H>>,
    start: Ready<H>,
    end: Ready<H>,
}
fn identity(raw: &[u8]) -> Result<(&[u8], &[u8])> {
    let end = raw.iter().rposition(|b| *b == b'>').ok_or_else(|| Error::corrupt("invalid rebase identity"))?;
    raw.split_at_checked(end.saturating_add(1)).ok_or_else(|| Error::corrupt("invalid identity length"))
}
fn prepare<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    request: &Request<'_>,
    start: Ready<H>,
    mut pending: fori_diff::merge::Plan<H>,
    ids: &[Id<H>],
) -> Result<Chain<H>> {
    let mut scratch = Vec::new();
    let mut picks = Vec::new();
    let mut tree = start.tree;
    let mut tip = start.tip;
    let committer = ctx.repo.config.committer()?;
    let (who, _) = identity(&committer)?;
    for &source in ids {
        let mut step = plan::prepare(ctx, machine, tree, source, &mut pending)?;
        machine.objects.read(&source, &mut scratch)?;
        let original = Commit::<H>::parse(&scratch)?;
        let author =
            original.headers().find_map(|h| h.value(b"author")).ok_or_else(|| Error::corrupt("missing author"))?;
        if original.headers().any(|h| h.value(b"encoding").is_some()) {
            return Err(Error::unsupported("rebase commit encoding"));
        }
        if !step.merged.plan.clean() {
            if request.signoff || request.author_date {
                return Err(Error::unsupported("rebase conflict with modified identity"));
            }
            let pause = Pause::prepare(ctx, machine.objects, &scratch, step.base, original.tree, machine.minimum)?;
            picks.push(Pick { source, plan: step, commit: Outcome::Conflict(pause) });
            break;
        }
        let commit = if step.merged.root == tree && original.tree != step.base {
            if !request.reapply {
                return Err(Error::unsupported("duplicate rebase patch detection"));
            }
            Outcome::Drop
        } else {
            if request.signoff {
                let trailer = [b"Signed-off-by: ".as_slice(), who, b"\n"].concat();
                if !step.text.ends_with(&trailer) {
                    if !step.text.ends_with(b"\n") {
                        step.text.push(b'\n');
                    }
                    if !step.text.ends_with(b"\n\n") {
                        step.text.push(b'\n');
                    }
                    step.text.extend_from_slice(&trailer);
                }
            }
            let dated;
            let actor = if request.author_date {
                dated = [who, identity(author)?.1].concat();
                &dated
            } else {
                &committer
            };
            tree = step.merged.root;
            let body = record::encode(tree, &[tip], author, actor, &step.text);
            tip = hash_object(ObjectKind::Commit, &body)?;
            Outcome::Commit(tip, body)
        };
        picks.push(Pick { source, plan: step, commit });
    }
    Ok(Chain { pending, picks, start, end: Ready { tip, tree } })
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let [arg] = args
        && matches!(arg.as_bytes(), b"--continue" | b"--skip" | b"--abort" | b"--quit" | b"--show-current-patch")
    {
        return control::run::<H>(ctx, arg.as_bytes());
    }
    let request = parse(ctx, args)?;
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
        let file = git.join(name);
        if file.try_exists().map_err(|e| Error::io("stat", file, e))? {
            return Err(Error::unsupported("operation in progress"));
        }
    }
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    for event in [
        "pre-rebase",
        "post-rewrite",
        "post-checkout",
        "reference-transaction",
        "post-index-change",
        "post-commit",
        "prepare-commit-msg",
    ] {
        if hooks.find(event).is_some() || hooks.configured(event)?.next().is_some() {
            return Err(Error::unsupported("observed rebase"));
        }
    }
    let refs = refs::store::<H>(ctx)?;
    let objects = ctx.objects::<H>()?;
    let resolved = refs.resolve(RefName::new(b"HEAD")?)?;
    let before = resolved.id.ok_or_else(|| Error::invalid("cannot rebase unborn HEAD"))?;
    let short = resolved.name.strip_prefix(b"refs/heads/").ok_or_else(|| Error::unsupported("detached rebase"))?;
    let upstream = ranges::commit(ctx, &objects, request.upstream)?;
    let onto = ranges::commit(ctx, &objects, request.onto)?;
    let machine = Replay {
        objects: &objects,
        refs: &*refs,
        action: Action::Pick,
        opts: Options::default(),
        minimum: revision::minimum(&ctx.repo.config, &objects)?,
        strategy: merge::settings(&ctx.repo.config)?,
        rerere: crate::rerere::enabled(ctx)?,
    };
    let (old, _) = plan::start(ctx, &machine, before)?;
    let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let scan = fori_work::scan(&ctx.repo, &image.index, fori_work::Untracked::No)?;
    let mut dirty = false;
    crate::status::refresh_after(ctx, &image, &objects, &scan, None, |_, _, _, _| dirty = true, || Ok(()))?;
    if dirty {
        eprintln!("error: cannot rebase: You have unstaged changes.\nerror: Please commit or stash them.");
        return Ok(ExitStatus::Failure);
    }
    let mut graph = ranges::history(ctx, &objects)?;
    let mut ids = Vec::new();
    let mut linear = true;
    let mut walk = graph.excluding(&[before], &[upstream], Default::default())?;
    let mut page = Page::default();
    while walk.read_page(Need::Bodies, 256, &mut page)? {
        for (id, raw) in page.bodies() {
            let commit = Commit::<H>::parse(raw)?;
            if commit.parents().nth(1).is_none() {
                ids.push(id);
            } else {
                linear = false;
            }
        }
    }
    drop(walk);
    if !linear {
        return Err(Error::unsupported("nonlinear rebase history"));
    }
    if !request.force && upstream == onto && graph.is_ancestor(onto, before)? {
        if !request.quiet {
            ctx.line(&[b"Current branch ".as_slice(), short, b" is up to date."].concat())?;
        }
        state::operation_head(ctx, &*refs, b"REBASE_HEAD", None)?;
        state::finish_merge(ctx, &*refs)?;
        return Ok(ExitStatus::Success);
    }
    ids.reverse();
    let start = Ready { tip: onto, tree: revision::tree(&objects, onto, &mut Vec::new())? };
    let chain = prepare(ctx, &machine, &request, start, Default::default(), &ids)?;
    merge::preflight::target(ctx, &objects, old, chain.start.tree, None)?;
    merge::preflight::target(ctx, &objects, old, chain.end.tree, Some(&chain.pending))?;
    let journal = Journal::plan(&objects, &ids, before, onto, machine.minimum)?;
    let original = Original { before: Ready { tip: before, tree: old }, branch: &resolved.name };
    chain.publish(ctx, &machine, &request, original, journal, None)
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
impl<H: HashKind> Chain<H> {
    /// A resolution editor can change the first parent after preflight.
    /// Descendant trees are unchanged; re-encode only their parent links.
    fn reparent(&mut self, tip: Id<H>) -> Result<()> {
        self.start.tip = tip;
        let mut parent = tip;
        for pick in &mut self.picks {
            if let Outcome::Commit(id, body) = &mut pick.commit {
                let line = body.split_mut(|b| *b == b'\n').nth(1).ok_or_else(|| Error::corrupt("missing parent"))?;
                let field = line.get_mut(b"parent ".len()..).ok_or_else(|| Error::corrupt("invalid parent field"))?;
                let hex = parent.hex();
                if field.len() != hex.as_bytes().len() {
                    return Err(Error::corrupt("invalid parent length"));
                }
                field.copy_from_slice(hex.as_bytes());
                *id = hash_object(ObjectKind::Commit, body)?;
                parent = *id;
            }
        }
        self.end.tip = parent;
        Ok(())
    }
    fn publish(
        self,
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        request: &Request<'_>,
        original: Original<'_, H>,
        journal: Journal,
        resume: Option<control::Resume<H>>,
    ) -> Result<ExitStatus> {
        let refs = machine.refs;
        let objects = machine.objects;
        let Original { before, branch } = original;
        let count = journal.count();
        let advice = ctx.repo.config.boolean("advice.mergeconflict", true)?;
        for pick in &self.picks {
            pick.plan.install(objects, &self.pending)?;
            if let Outcome::Commit(id, body) = &pick.commit
                && objects.write(ObjectKind::Commit, body)? != *id
            {
                return Err(Error::corrupt("rebase commit id changed"));
            }
        }
        let operation = if resume.as_ref().is_some_and(|r| r.skip) {
            switch::Operation::Discard
        } else {
            switch::Operation::Switch
        };
        if !switch::transition(ctx, objects, Some(before.tree), self.end.tree, operation, true)? {
            return Ok(ExitStatus::Failure);
        }
        let (onto, completed) = if let Some(saved) = resume {
            switch::clear_state(ctx, refs, &ctx.repo.config.committer()?)?;
            (saved.onto, saved.completed)
        } else {
            journal.begin(ctx, branch, before.tip, self.start.tip, request)?;
            let previous = refs.resolve(RefName::new(b"ORIG_HEAD")?)?.id;
            update(
                ctx,
                refs,
                b"ORIG_HEAD",
                previous.map_or(Expected::Any, Expected::Id),
                Change::Set(before.tip),
                b"rebase: updating ORIG_HEAD",
            )?;
            let start = [b"rebase (start): checkout ".as_slice(), request.onto].concat();
            update(ctx, refs, b"HEAD", Expected::Id(before.tip), Change::Set(self.start.tip), &start)?;
            (self.start.tip, 0)
        };
        state::finish_merge(ctx, refs)?;
        state::operation_head(ctx, refs, b"REBASE_HEAD", None)?;
        let mut head = self.start.tip;
        for (i, pick) in self.picks.into_iter().enumerate() {
            let number = completed.saturating_add(i).saturating_add(1);
            journal.advance(ctx, number)?;
            if !request.quiet {
                eprint!("Rebasing ({number}/{count})\r");
            }
            if let Outcome::Conflict(pause) = pick.commit {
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
                state::state(ctx, "MERGE_MSG", &step.text)?;
                state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", Some(pick.source))?;
                let hex = pick.source.hex();
                let short = revision::abbreviated(objects, pick.source, &hex, machine.minimum)?;
                let short = String::from_utf8_lossy(short);
                let title = String::from_utf8_lossy(message::subject(&step.text));
                eprintln!("error: could not apply {short}... {title}");
                if advice {
                    // Rebase advice from Git sequencer.c.
                    eprintln!(
                        "hint: Resolve all conflicts manually, mark them as resolved with\nhint: \"git add/rm <conflicted_files>\", then run \"git rebase --continue\".\nhint: You can instead skip this commit: run \"git rebase --skip\".\nhint: To abort and get back to the state before \"git rebase\", run \"git rebase --abort\".\nhint: Disable this message with \"git config set --global advice.mergeConflict false\""
                    );
                }
                state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", None)?;
                if machine.rerere {
                    crate::rerere::record::<H>(ctx)?;
                }
                pause.save(ctx, pick.source, &step.text)?;
                state::operation_head(ctx, refs, b"REBASE_HEAD", Some(pick.source))?;
                eprintln!("Could not apply {short}... # {title}");
                return Ok(ExitStatus::Failure);
            }
            state::auto_merge(ctx, pick.plan.merged.root, None)?;
            state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", Some(pick.source))?;
            let title = message::subject(&pick.plan.text);
            if let Outcome::Commit(id, _) = pick.commit {
                let log = [b"rebase (pick): ".as_slice(), title].concat();
                update(ctx, refs, b"HEAD", Expected::Id(head), Change::Set(id), &log)?;
                head = id;
                state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", None)?;
            } else {
                state::operation_head(ctx, refs, b"CHERRY_PICK_HEAD", None)?;
                state::finish_merge(ctx, refs)?;
                eprintln!(
                    "dropping {} {} -- patch contents already upstream",
                    pick.source,
                    String::from_utf8_lossy(title)
                );
            }
        }
        let log = [b"rebase (finish): ".as_slice(), branch, b" onto ", onto.hex().as_bytes()].concat();
        update(ctx, refs, branch, Expected::Id(before.tip), Change::Set(head), &log)?;
        let log = [b"rebase (finish): returning to ".as_slice(), branch].concat();
        update(ctx, refs, b"HEAD", Expected::Any, Change::Symbolic(RefName::new(branch)?), &log)?;
        journal.finish(ctx)?;
        if !request.quiet {
            eprintln!("Successfully rebased and updated {}.", String::from_utf8_lossy(branch));
        }
        Ok(ExitStatus::Success)
    }
}
