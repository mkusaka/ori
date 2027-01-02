use super::{Action, Progress, Ready, Redundant, Replay, message, promised::Inputs};
use crate::effects::sequence::{Publication, ReplayFile, TodoFile};
use crate::{Context, ExitStatus, effects::sequence as state, prune_packed::Stamp, ranges};
use fori_core::{Error, HashKind, Id, Result};
use fori_history::{Commit, Need, Page};
use fori_refs::{RefName, RefStore, Resolved};
use std::io::Write;

pub(super) struct Todo<H: HashKind> {
    steps: Vec<(Id<H>, usize)>,
    first_body: Option<(Id<H>, Vec<u8>)>,
    text: Vec<u8>,
    persist: bool,
}

pub(super) fn pseudo(arg: &[u8]) -> bool {
    matches!(
        arg,
        b"--not"
            | b"--do-walk"
            | b"--no-walk"
            | b"--no-walk=sorted"
            | b"--no-walk=unsorted"
            | b"--branches"
            | b"--tags"
            | b"--remotes"
    ) || [b"--glob=".as_slice(), b"--tags=", b"--branches=", b"--remotes=", b"--exclude="]
        .iter()
        .any(|prefix| arg.starts_with(prefix))
}

pub(super) fn plan<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    names: &[&[u8]],
    mut options: fori_history::Options,
    reverse: bool,
) -> Result<Todo<H>> {
    if names.contains(&b"".as_slice()) {
        ctx.root()?;
        return Err(Error::invalid("bad revision ''"));
    }
    let mut persist = names.iter().any(|name| {
        !name.starts_with(b"--")
            && (name.ends_with(b"^!") || name.ends_with(b"^@") || name.windows(2).any(|s| matches!(s, b"^-" | b"..")))
    });
    let mut ids = Vec::new();
    let objects = machine.objects;
    if persist
        || options != Default::default()
        || names.iter().any(|name| name.starts_with(b"^") || name.starts_with(b"-"))
    {
        let mut graph = ranges::history(ctx, objects)?;
        let mut range = ranges::Range::replay();
        let mut traverse = false;
        let mut sorted = false;
        for &arg in names {
            match arg {
                b"--do-walk" => traverse = true,
                b"--no-walk" | b"--no-walk=sorted" | b"--no-walk=unsorted" => {
                    traverse = false;
                    if arg != b"--no-walk" {
                        sorted = arg == b"--no-walk=sorted";
                    }
                }
                _ => {
                    if arg.starts_with(b"-") && !pseudo(arg) {
                        return Err(Error::unsupported("replay revision option"));
                    }
                    let tips = range.tips.len();
                    let negative = range.negative.len();
                    range.add(ctx, objects, &mut graph, arg)?;
                    traverse |= range.negative.len() != negative;
                    // Only a group that contributed a revision affects single-pick recovery.
                    persist |= arg.starts_with(b"--") && range.tips.len() != tips;
                }
            }
        }
        persist |= traverse || range.tips.len() > 1 || !range.negative.is_empty();
        if !traverse {
            // A late --no-walk hides excluded tips, not their ancestors.
            let excluded: std::collections::HashSet<_> = range.negative.drain(..).collect();
            range.tips.retain(|id| !excluded.contains(id));
            options.order = fori_history::Order::Default;
        }
        let mut walk = graph.excluding(&range.tips, &range.negative, options)?;
        if !traverse {
            walk.tips_only(sorted)?;
        }
        let mut page = Page::default();
        while walk.read_page(Need::Ids, 256, &mut page)? {
            ids.extend_from_slice(page.ids());
        }
        // Filter and limit before reversing, and only invert genuine walks for picks.
        if (traverse && machine.action == Action::Pick) != reverse {
            ids.reverse();
        }
        let first_body = ids.first().and_then(|&id| graph.into_verified_commit(id).map(|body| (id, body)));
        return Todo::new(ids, first_body, persist);
    }
    for name in names {
        ids.push(ranges::commit(ctx, objects, name)?);
    }
    if ids.len() > 1 {
        persist = true;
        let mut seen = std::collections::HashSet::new();
        ids.retain(|id| seen.insert(*id));
    }
    if reverse {
        ids.reverse();
    }
    Todo::new(ids, None, persist)
}

impl<H: HashKind> Todo<H> {
    fn new(ids: Vec<Id<H>>, first_body: Option<(Id<H>, Vec<u8>)>, persist: bool) -> Result<Self> {
        if ids.is_empty() {
            return Err(Error::invalid("empty commit set passed"));
        }
        let steps = ids.into_iter().map(|id| (id, 0)).collect();
        Ok(Self { steps, first_body, text: Vec::new(), persist })
    }
}

/// Only a direct parent edge skips commit creation. Otherwise --ff still
/// replays the patch, including the ordinary staged-change diagnostic.
fn forward<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    head: &Resolved<H>,
    todo: &Todo<H>,
) -> Result<Option<ExitStatus>> {
    let [(id, _)] = todo.steps.as_slice() else { return Err(Error::invalid("missing pick")) };
    let mut raw = Vec::new();
    if machine.objects.read(id, &mut raw)? != fori_core::ObjectKind::Commit {
        return Err(Error::invalid("expected commit"));
    }
    let target = Commit::<H>::parse(&raw)?;
    if super::plan::parent(machine.opts.mainline, &target)? != head.id {
        return Ok(None);
    }
    let image = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let before = if let Some(tip) = head.id {
        let super::plan::Start::Ready(tree, _) = super::plan::start(ctx, machine, tip, &image.index)? else {
            return Ok(None);
        };
        Some(Ready { tip, tree })
    } else {
        crate::merge::preflight::index(ctx, &image.index)?;
        if image.index.slots().next().is_some() {
            return Err(Error::invalid("staged changes on unborn branch"));
        }
        None
    };
    advance(ctx, machine, &head.name, before, *id, target.tree)?;
    Ok(Some(ExitStatus::Success))
}

fn advance<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    checkout: &[u8],
    before: Option<Ready<H>>,
    id: Id<H>,
    tree: Id<H>,
) -> Result<()> {
    use fori_refs::{Change, Edit, Expected, Follow};
    let name = RefName::new(b"HEAD")?;
    let tip = before.as_ref().map(|r| r.tip);
    let verify = || {
        let current = machine.refs.resolve(name)?;
        if current.name != checkout || current.id != tip {
            return Err(Error::invalid("HEAD changed during fast-forward pick; inspect the checkout before recovery"));
        }
        Ok(())
    };
    super::check_checkout_locks(ctx, checkout)?;
    verify()?;
    if !crate::switch::fast_forward(ctx, machine.objects, before.map(|r| r.tree), tree, false)? {
        return Err(Error::invalid("cherry-pick failed"));
    }
    let edit = Edit {
        name,
        expected: tip.map_or(Expected::Missing, Expected::Id),
        change: Change::Set(id),
        follow: Follow::Dereference,
        message: b"cherry-pick: fast-forward",
    };
    // A preparing hook can redirect symbolic HEAD to a peer at the same tip.
    crate::effects::refs::publish_with(ctx, machine.refs, &[edit], false, verify)?;
    let after = machine.refs.resolve(name)?;
    if after.name != checkout || after.id != Some(id) {
        return Err(Error::invalid("HEAD changed after fast-forward pick; inspect the checkout before recovery"));
    }
    Ok(())
}

fn options<H: HashKind>(ctx: &Context<'_>, machine: &Replay<'_, H>) -> Result<()> {
    let opts = &machine.opts;
    let mut body = Vec::new();
    for (key, value) in [
        ("no-commit", opts.no_commit.then_some(true)),
        ("edit", opts.edit),
        ("allow-empty", opts.allow_empty.then_some(true)),
        ("allow-empty-message", opts.empty_message.then_some(true)),
        ("drop-redundant-commits", opts.drop_redundant.then_some(true)),
        ("keep-redundant-commits", opts.keep_redundant.then_some(true)),
        ("signoff", opts.signoff.then_some(true)),
        ("record-origin", opts.origin.then_some(true)),
        ("allow-ff", opts.forward.then_some(true)),
    ] {
        if let Some(v) = value {
            writeln!(body, "\t{key} = {v}").map_err(crate::output_error)?;
        }
    }
    if let Some(n) = opts.mainline {
        writeln!(body, "\tmainline = {n}").map_err(crate::output_error)?;
    }
    opts.strategy.append(&mut body, opts.signing.as_deref())?;
    if let Some(auto) = opts.rerere_auto {
        writeln!(body, "\tallow-rerere-auto = {auto}").map_err(crate::output_error)?;
    }
    if let Some(cleanup) = opts.cleanup {
        use crate::commit::Cleanup;
        let name = match cleanup {
            Cleanup::Whitespace => "whitespace",
            Cleanup::Verbatim => "verbatim",
            Cleanup::Scissors => "scissors",
            Cleanup::Strip => "strip",
        };
        writeln!(body, "\tdefault-msg-cleanup = {name}").map_err(crate::output_error)?;
    }
    if !body.is_empty() {
        ReplayFile::Options.write(ctx, &[b"[options]\n".as_slice(), &body].concat())?;
    }
    Ok(())
}

pub(super) fn execute<H: HashKind>(
    ctx: &mut Context<'_>,
    replay: Replay<'_, H>,
    head: Resolved<H>,
    mut todo: Todo<H>,
) -> Result<ExitStatus> {
    let machine = &replay;
    if machine.opts.forward
        && !todo.persist
        && let Some(status) = forward(ctx, machine, &head, &todo)?
    {
        return Ok(status);
    }
    let image = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let start = if let Some(tip) = head.id {
        // A range walk may have overwritten its last verified body. Keep
        // the commit read by the staged-path check when the todo needs it too.
        let first = todo.steps.first().is_some_and(|(id, _)| *id == tip).then_some(&mut todo.first_body);
        super::plan::start_with_body(ctx, machine, tip, &image.index, first)?
    } else if machine.opts.forward && todo.persist {
        crate::merge::preflight::index(ctx, &image.index)?;
        if image.index.slots().next().is_some() {
            super::plan::Start::Staged
        } else {
            let tree = fori_core::hash_object(fori_core::ObjectKind::Tree, b"")?;
            super::plan::Start::Ready(tree, Default::default())
        }
    } else {
        return Err(Error::unsupported("replay onto unborn branch"));
    };
    let tip = head.id.unwrap_or_else(Id::null);
    let super::plan::Start::Ready(tree, pending) = start else {
        if todo.persist {
            todo.visit(machine, |_, _, _| Ok(()))?;
        }
        let hint = ctx.repo.config.boolean("advice.commitbeforemerge", true)?;
        let refresh = state::refresh_snapshot(ctx, machine.objects, image)?;
        if todo.persist {
            let _ = todo.begin(ctx, machine, tip, false, !refresh.published && refresh.blocked.is_none())?;
            if let Publication::Stopped = TodoFile::Sequencer.prepare(&todo.text, ()).publish(ctx)? {
                return Err(Error::invalid(format!("{} failed", machine.action.command())));
            }
        }
        let action = machine.action.command();
        eprintln!("error: your local changes would be overwritten by {action}.");
        if hint {
            eprintln!("hint: commit your changes or stash them to proceed.");
        }
        return Err(Error::invalid(format!("{action} failed")));
    };
    let mut inputs = None;
    let mut machine = replay;
    let mut batch = Batch::prepare(ctx, &machine, tree, pending, todo, &mut inputs)?;
    if tip.is_null() && batch.plans.first().and_then(|step| step.forward_parent) != Some(tip) {
        return Err(Error::unsupported("non-root pick onto unborn branch"));
    }
    // The first index refresh and todo setup can already run hooks.
    if let Some(first) = batch.plans.first() {
        batch.first_draft = first.capture_draft(ctx, &machine, tip)?;
    }
    let installed;
    if let Some(inputs) = inputs {
        installed = inputs.install(ctx, machine.objects)?;
        machine.objects = &installed;
    }
    let refresh = state::refresh_snapshot(ctx, machine.objects, image)?;
    batch.defer &= refresh.clean && refresh.blocked.is_none();
    batch.refreshed = !refresh.published && refresh.blocked.is_none();
    if !batch.todo.persist
        && let Some(path) = refresh.blocked
    {
        return Err(lock_failure(&path, machine.action));
    }
    batch.publish(ctx, &machine, &head.name, Ready { tip, tree }, false)
}

fn lock_failure(path: &std::path::Path, action: super::Action) -> Error {
    // Git lockfile.c:unable_to_lock_message, before the parent's fatal.
    eprintln!(
        "error: Unable to create '{}': File exists.\n\nAnother git process seems to be running in this repository, or the lock file may be stale",
        path.display()
    );
    Error::invalid(format!("{} failed", action.command()))
}

impl<H: HashKind> Todo<H> {
    /// A new list and its merge plans need the same source headers and
    /// unambiguous names. Resume instead retains the user's original text.
    fn visit(
        &mut self,
        machine: &Replay<'_, H>,
        mut visit: impl FnMut(Id<H>, &Commit<'_, H>, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let render = self.persist && self.text.is_empty();
        let ids: Vec<_> = self.steps.iter().map(|&(id, _)| id).collect();
        let mut widths = vec![0; ids.len()];
        machine.objects.abbreviations(&ids, machine.minimum, &mut widths)?;
        let mut buf = Vec::new();
        for ((id, offset), width) in self.steps.iter_mut().zip(widths) {
            if let Some((_, body)) = self.first_body.take().filter(|(cached, _)| cached == id) {
                buf = body;
            } else if machine.objects.read(id, &mut buf)? != fori_core::ObjectKind::Commit {
                return Err(Error::invalid("expected commit"));
            }
            let commit = Commit::<H>::parse(&buf)?;
            let hex = id.hex();
            let short = hex.as_bytes().get(..width).ok_or_else(|| Error::corrupt("invalid abbreviation length"))?;
            if render {
                *offset = self.text.len();
                self.text.extend_from_slice(machine.action.verb().as_bytes());
                self.text.push(b' ');
                self.text.extend_from_slice(short);
                self.text.push(b' ');
                let body = message::body(commit.message());
                self.text.extend_from_slice(body.split(|&b| b == b'\n').next().unwrap_or_default());
                self.text.push(b'\n');
            }
            visit(*id, &commit, short)?;
        }
        Ok(())
    }

    fn begin(
        &self,
        ctx: &Context<'_>,
        machine: &Replay<'_, H>,
        tip: Id<H>,
        resuming: bool,
        refreshed: bool,
    ) -> Result<Option<std::path::PathBuf>> {
        if !self.persist {
            return Ok(None);
        }
        if !resuming {
            state::begin(ctx)?;
            let start = [tip.hex().as_bytes(), b"\n"].concat();
            ReplayFile::Head.write(ctx, &start)?;
            options(ctx, machine)?;
            ReplayFile::AbortSafety.write(ctx, &start)?;
        }
        // Entering a list (including the empty tail after --skip) is
        // observable even when both transient refs are already absent.
        let blocked = if refreshed { None } else { state::refresh_replay(ctx, machine.objects)? };
        state::discard(ctx, "MERGE_LABELS")?;
        state::operation_head(ctx, machine.refs, b"AUTO_MERGE", None)?;
        state::operation_head(ctx, machine.refs, b"REBASE_HEAD", None)?;
        Ok(blocked)
    }
}

/// Keep only the source fields that publication can still observe. The
/// commit buffer itself is reused while planning the rest of the batch.
pub(super) struct Step<H: HashKind> {
    forward_parent: Option<Id<H>>,
    pub plan: super::plan::Prepared<H>,
    pub author: Vec<u8>,
    pub empty: Option<Redundant>,
    pub title: Vec<u8>,
}

impl<H: HashKind> Step<H> {
    fn capture_draft(&self, ctx: &Context<'_>, machine: &Replay<'_, H>, tip: Id<H>) -> Result<Option<Stamp>> {
        if machine.opts.no_commit
            || !self.plan.merged.plan.clean()
            || self.forward_parent == Some(tip)
            || self.empty == Some(Redundant::Drop)
        {
            return Ok(None);
        }
        if self.empty == Some(Redundant::Stop)
            || machine.opts.edit == Some(true)
            || super::rebase::has_hook(ctx, "prepare-commit-msg")?
        {
            let path = ctx.repo.layout.git_dir.join("COMMIT_EDITMSG");
            super::check_locks([path.with_extension("lock")])?;
            return Stamp::get(&path);
        }
        Ok(None)
    }
}

pub(super) struct Batch<H: HashKind> {
    initial: Vec<Id<H>>,
    pending: fori_diff::merge::Plan<H>,
    plans: Vec<Step<H>>,
    todo: Todo<H>,
    defer: bool,
    recheck_index: bool,
    refreshed: bool,
    first_draft: Option<Stamp>,
}
impl<H: HashKind> Batch<H> {
    pub(super) fn prepare(
        ctx: &Context<'_>,
        machine: &Replay<'_, H>,
        tree: Id<H>,
        mut pending: fori_diff::merge::Plan<H>,
        mut todo: Todo<H>,
        inputs: &mut Option<Inputs<H>>,
    ) -> Result<Self> {
        let initial: Vec<_> = pending.trees.keys().copied().collect();
        let attr_index = fori_index::Image::empty();
        let mut integrate =
            crate::merge::replay_with_children(&ctx.repo, machine.objects, &attr_index, tree, Some(ctx))?;
        let mut ours = tree;
        let mut plans = Vec::new();
        let mut stopped = false;
        let partial = !todo.steps.is_empty() && Inputs::<H>::enabled(ctx)?;
        todo.visit(machine, |id, commit, short| {
            if !stopped {
                if partial {
                    Inputs::extend(inputs, ctx, machine, ours, commit, Some(&pending))?;
                }
                let source = (id, commit, short);
                let plan = if let Some(staged) = inputs.as_ref() {
                    let store = &staged.objects;
                    let mut merge = crate::merge::replay_with_children(&ctx.repo, store, &attr_index, tree, Some(ctx))?;
                    super::plan::for_commit(ctx, machine, store, ours, source, &mut pending, &mut merge)?
                } else {
                    super::plan::for_commit(ctx, machine, machine.objects, ours, source, &mut pending, &mut integrate)?
                };
                stopped = !plan.merged.plan.clean();
                let title = if stopped || ours == plan.merged.root {
                    message::subject(commit.message()).to_vec()
                } else {
                    Vec::new()
                };
                let author = if machine.action == Action::Pick && !machine.opts.no_commit && !stopped {
                    commit
                        .headers()
                        .find_map(|h| h.value(b"author"))
                        .ok_or_else(|| Error::corrupt("missing author"))?
                        .to_vec()
                } else {
                    Vec::new()
                };
                let forward_parent = if machine.opts.forward && plan.base == ours {
                    if stopped || plan.merged.root != commit.tree {
                        return Err(Error::unsupported("nontrivial fast-forward pick strategy"));
                    }
                    Some(super::plan::parent(machine.opts.mainline, commit)?.unwrap_or_else(Id::null))
                } else {
                    None
                };
                let initial = plan.base == commit.tree;
                let keep = if initial { machine.opts.allow_empty } else { machine.opts.keep_redundant };
                let empty = (ours == plan.merged.root && !stopped && !machine.opts.no_commit).then_some(if keep {
                    Redundant::Keep
                } else if !initial && machine.opts.drop_redundant {
                    Redundant::Drop
                } else {
                    Redundant::Stop
                });
                ours = plan.merged.root;
                plans.push(Step { forward_parent, empty, plan, author, title });
            }
            Ok(())
        })?;
        let mut defer = machine.action == Action::Pick
            && machine.opts.no_commit
            && plans.len() > 1
            && plans.iter().all(|p| p.plan.plain && p.plan.merged.plan.clean() && p.plan.output.is_empty());
        let mut recheck_index = false;
        if defer || machine.opts.forward {
            let hooks = fori_repo::Hooks::new(&ctx.repo)?;
            for event in ["post-index-change", "reference-transaction"] {
                if hooks.find(event).is_some() || hooks.configured(event)?.next().is_some() {
                    defer = false;
                    recheck_index = machine.opts.forward;
                    break;
                }
            }
        }
        Ok(Self { initial, pending, plans, todo, defer, recheck_index, refreshed: false, first_draft: None })
    }
    pub(super) fn publish(
        self,
        ctx: &mut Context<'_>,
        machine: &Replay<'_, H>,
        checkout: &[u8],
        mut ready: Ready<H>,
        resuming: bool,
    ) -> Result<ExitStatus> {
        let Self { initial, pending, plans, todo, defer, recheck_index, refreshed, mut first_draft } = self;
        // A just-completed resolution can legitimately leave a new draft.
        if resuming && let Some(first) = plans.first() {
            first_draft = first.capture_draft(ctx, machine, ready.tip)?;
        }
        let defer = defer && !resuming;
        for id in initial {
            let bytes = pending.trees.get(&id).ok_or_else(|| Error::corrupt("missing index tree"))?;
            if machine.objects.write(fori_core::ObjectKind::Tree, bytes)? != id {
                return Err(Error::corrupt("invalid index tree"));
            }
        }
        machine.check_head(checkout, ready.tip)?;
        let mut blocked = todo.begin(ctx, machine, ready.tip, resuming, refreshed)?;
        if todo.persist {
            // Clearing transient refs runs hooks even when the refs were absent.
            machine.check_head(checkout, ready.tip)?;
        }
        let count = plans.len();
        for (number, ((id, offset), step)) in todo.steps.into_iter().zip(plans).enumerate() {
            let draft = if number == 0 { first_draft } else { step.capture_draft(ctx, machine, ready.tip)? };
            let step = if todo.persist {
                // Private -n trees have not reached the index. Revalidate
                // exclusion at each step but keep the entire batch retryable.
                let start = if defer { 0 } else { offset };
                let remaining = todo.text.get(start..).ok_or_else(|| Error::corrupt("invalid todo position"))?;
                let Publication::Running(step) = TodoFile::Sequencer.prepare(remaining, step).publish(ctx)? else {
                    return Err(Error::invalid(format!("{} failed", machine.action.command())));
                };
                step
            } else {
                step
            };
            if let Some(path) = blocked.take() {
                return Err(lock_failure(&path, machine.action));
            }
            // A ref or index hook can stage an unrelated file that checkout would carry forward.
            if recheck_index && !ready.tip.is_null() {
                let image = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
                if let super::plan::Start::Staged = super::plan::start(ctx, machine, ready.tip, &image.index)? {
                    return Err(Error::invalid("index changed during cherry-pick; save staged edits before recovery"));
                }
            }
            // Only publication knows the actual tip after a conflict resolution or a dropped pick.
            if step.forward_parent == Some(ready.tip) {
                let tree = step.plan.merged.root;
                advance(ctx, machine, checkout, (!ready.tip.is_null()).then_some(ready), id, tree)?;
                ready = Ready { tip: id, tree };
                ReplayFile::AbortSafety.write(ctx, &[id.hex().as_bytes(), b"\n"].concat())?;
                continue;
            }
            step.plan.install(machine.objects, &pending)?;
            if defer && number.saturating_add(1) < count {
                // With -n and no observers, the intermediate trees are private.
                // Keep the whole todo restartable until the one final checkout.
                state::auto_merge(ctx, machine.objects, step.plan.merged.root, None)?;
                machine.check_head(checkout, ready.tip)?;
                continue;
            }
            let before = ready.tip;
            let progress = ready.step(ctx, machine, checkout, id, step, draft)?;
            if todo.persist {
                // Never authorize a rollback from a peer's tip observed after a hook.
                let tip = match &progress {
                    Progress::Advanced(next) => next.tip,
                    Progress::Stopped => before,
                };
                machine.check_head(checkout, tip)?;
                ReplayFile::AbortSafety.write(ctx, &[tip.hex().as_bytes(), b"\n"].concat())?;
            }
            match progress {
                Progress::Advanced(next) => ready = next,
                Progress::Stopped => return Ok(ExitStatus::Failure),
            }
        }
        if todo.persist {
            state::forget(ctx)?;
        }
        Ok(ExitStatus::Success)
    }
}

// A revert can have the same title as the preceding revert and need not
// have the source author. Match its attribution, including --reference.
fn reverted<H: HashKind>(machine: &Replay<'_, H>, id: Id<H>, message: &[u8]) -> Result<bool> {
    let Some(rest) = message.split(|&b| b == b'\n').find_map(|line| line.strip_prefix(b"This reverts commit ")) else {
        return Ok(false);
    };
    let hex = id.hex();
    if let Some(tail) = rest.strip_prefix(hex.as_bytes()) {
        return Ok(matches!(tail, b"." | b", reversing") || tail.starts_with(b" ("));
    }
    let short = crate::revision::abbreviated(machine.objects, id, &hex, machine.minimum)?;
    Ok(rest.strip_prefix(short).is_some_and(|tail| tail.starts_with(b" (")))
}

fn replay_base<H: HashKind>(parent: Option<Id<H>>, pending: &mut fori_diff::merge::Plan<H>) -> Result<Id<H>> {
    if let Some(tree) = parent {
        return Ok(tree);
    }
    let empty = fori_core::hash_object(fori_core::ObjectKind::Tree, b"")?;
    pending.trees.insert(empty, Vec::new());
    Ok(empty)
}

// A reused commit message can name the right source while changing the
// wrong lines. Reconstruct the replay from HEAD's parent, not from HEAD.
fn completed<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    (id, source): (Id<H>, &Commit<'_, H>),
    tip: Id<H>,
    head: &Commit<'_, H>,
    index: &fori_index::Image<H>,
) -> Result<bool> {
    // A fast-forward onto an unborn branch has no parent to replay against.
    if machine.opts.forward && id == tip {
        return Ok(true);
    }
    let Some(before) = head.parents().next() else { return Ok(false) };
    let previous = crate::revision::tree(machine.objects, before, &mut Vec::new())?;
    let parent = super::plan::parent(machine.opts.mainline, source)?
        .map(|id| crate::revision::tree(machine.objects, id, &mut Vec::new()))
        .transpose()?;
    // Earlier picks can already have added origin lines to the source.
    if machine.action == Action::Pick && machine.opts.origin {
        let origin = head
            .message()
            .rsplit(|&b| b == b'\n')
            .find_map(|line| line.strip_prefix(message::ORIGIN)?.strip_suffix(b")"));
        if origin != Some(id.hex().as_bytes()) {
            return Ok(false);
        }
    }
    let mut pending = fori_diff::merge::Plan::default();
    let base = replay_base(parent, &mut pending)?;
    if previous == head.tree && base != source.tree && !machine.opts.keep_redundant {
        return Ok(false);
    }
    let attrs = fori_index::Image::empty();
    let mut replay = crate::merge::replay_trees(&ctx.repo, machine.objects, &attrs, head.tree)?;
    let hex = id.hex();
    let short = crate::revision::abbreviated(machine.objects, id, &hex, machine.minimum)?;
    let (trees, ancestor, incoming) = super::plan::inputs(machine, source, short, base, previous);
    let labels: [&[u8]; 3] = [&ancestor, b"HEAD", &incoming];
    let merged = replay(trees, &fori_diff::merge::Options { labels, ..machine.strategy }, &pending)?;
    if merged.plan.clean() {
        return Ok(merged.root == head.tree);
    }
    // A previous manual resolution may have the same author, subject
    // and path. Bind the saved stages to this particular conflict.
    let prefix: &[u8] = match machine.action {
        Action::Pick => b"commit (cherry-pick): ",
        Action::Revert => b"commit: ",
    };
    let resolved = machine
        .refs
        .reflog(RefName::new(b"HEAD")?)?
        .entries()
        .next_back()
        .is_some_and(|entry| entry.old == before && entry.new == tip && entry.message.starts_with(prefix));
    if !resolved || merged.plan.conflicts.is_empty() {
        return Ok(false);
    }
    let mut conflicts = merged.plan.conflicts.iter().peekable();
    let mut last = None;
    for record in index.resolve_undo() {
        let record = record?;
        if last.is_some_and(|path| path >= record.path) {
            return Ok(false);
        }
        last = Some(record.path);
        if let Some((_, stages)) = conflicts.next_if(|(path, _)| path.as_slice() == record.path)
            && record.stages != stages.map(|item| item.map(|entry| (entry.mode, entry.id)))
        {
            return Ok(false);
        }
    }
    if conflicts.next().is_some() {
        return Ok(false);
    }
    // A manual resolution must also change a path touched by the source.
    let mut paths = std::collections::HashMap::new();
    let mut budget = crate::bounded::Budget::new(64 << 20);
    let store = crate::stage::Store(machine.objects);
    fori_diff::tree_to_tree(&store, parent, Some(source.tree), |change| {
        let input = if machine.action == Action::Pick { change.before } else { change.after };
        budget.charge(change.path.len().saturating_add(96))?;
        paths.insert(change.path.to_vec(), input);
        Ok(())
    })?;
    if paths.is_empty() {
        return Ok(true);
    }
    let mut overlap = false;
    fori_diff::tree_to_tree(&store, Some(previous), Some(head.tree), |change| {
        overlap |= paths.get(change.path).is_some_and(|&input| input != change.after);
        Ok(())
    })?;
    Ok(overlap)
}

pub(super) fn remaining<H: HashKind>(
    ctx: &Context<'_>,
    machine: &Replay<'_, H>,
    text: Vec<u8>,
    operation: Option<Id<H>>,
    committed: Option<(Id<H>, Id<H>, &fori_index::Image<H>)>,
) -> Result<Todo<H>> {
    let mut steps = Vec::new();
    let mut offset = 0usize;
    for line in text.split_inclusive(|b| *b == b'\n') {
        let mut fields = line.split(|b| b.is_ascii_whitespace()).filter(|part| !part.is_empty());
        if let Some(verb) = fields.next()
            && !verb.starts_with(b"#")
        {
            if verb != machine.action.verb().as_bytes() {
                return Err(Error::invalid("unexpected sequencer command"));
            }
            let name = fields.next().ok_or_else(|| Error::invalid("missing commit in todo"))?;
            let id = ranges::commit(ctx, machine.objects, name)?;
            steps.push((id, offset));
        }
        offset = offset.saturating_add(line.len());
    }
    let &(first, _) = steps.first().ok_or_else(|| Error::invalid("missing current sequencer command"))?;
    if operation.is_some_and(|id| id != first) {
        return Err(Error::invalid(
            "sequencer todo does not match the pending operation; inspect the journal before restarting",
        ));
    }
    if let Some((start, tip, index)) = committed {
        let mut source = Vec::new();
        let mut head = Vec::new();
        machine.objects.read(&first, &mut source)?;
        machine.objects.read(&tip, &mut head)?;
        let source = Commit::<H>::parse(&source)?;
        let head = Commit::<H>::parse(&head)?;
        let subject = message::subject(source.message());
        let picked = match machine.action {
            Action::Pick => {
                source.headers().find_map(|h| h.value(b"author")) == head.headers().find_map(|h| h.value(b"author"))
                    && subject == message::subject(head.message())
            }
            Action::Revert => reverted(machine, first, head.message())?,
        };
        // An earlier conflict followed by --quit and reset can leave the same
        // marker tree, draft and reflog as an interrupted --skip in this series.
        if tip == start || !picked || !completed(ctx, machine, (first, &source), tip, &head, index)? {
            let command = machine.action.command();
            let origin = if machine.opts.origin { " -x" } else { "" };
            let mainline = machine.opts.mainline.map(|n| format!(" -m {n}")).unwrap_or_default();
            return Err(Error::invalid(format!(
                "cannot verify the pending pick was committed: {} {first}. Save edits and inspect 'git status'.\n\
                 Use 'git {command} --skip' to omit this row, run 'git {command}{origin}{mainline} {first}' by hand \
                 then 'git {command} --continue', or use 'git {command} --abort'",
                machine.action.verb()
            )));
        }
    }
    steps.remove(0);
    Ok(Todo { steps, first_body: None, text, persist: true })
}

pub(super) fn quit<H: HashKind>(ctx: &Context<'_>, refs: &dyn RefStore<H>) -> Result<ExitStatus> {
    if ctx.repo.layout.git_dir.join("rebase-merge").exists() {
        return Err(Error::unsupported("rebase in progress"));
    }
    state::check_journal(&ctx.repo.layout.git_dir.join("sequencer"), None)?;
    for action in [Action::Pick, Action::Revert] {
        if refs.resolve(RefName::new(action.head())?)?.id.is_some() {
            state::operation_head(ctx, refs, action.head(), None)?;
        }
    }
    state::forget(ctx)?;
    state::finish_merge(ctx, refs)?;
    Ok(ExitStatus::Success)
}
