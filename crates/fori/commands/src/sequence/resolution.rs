//! A conflict resolution uses commit's ordinary published-index hook path,
//! unlike the fast path for a clean replay or an automatic merge commit.
use super::{Action, Ready, message, plan, record};
use crate::{
    Context, ExitStatus, commit,
    config::editor,
    effects::{
        hooks::{Hook, Outcome},
        state::{self, CommitState, Replay},
    },
    revision, stage,
};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};

pub(super) enum Kind<H: HashKind> {
    Merge(Vec<Id<H>>, Vec<u8>),
    Replay(Action, Id<H>),
}

pub(crate) fn merge_parents<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    tip: Id<H>,
    raw: &[u8],
) -> Result<Vec<Id<H>>> {
    let mut parents = vec![tip];
    for line in raw.trim_ascii_end().split(|b| *b == b'\n') {
        let mut id = Id::<H>::parse(line)?;
        match objects.header(&id)?.0 {
            ObjectKind::Commit => (),
            ObjectKind::Tag => {
                let mut data = Vec::new();
                objects.read(&id, &mut data)?;
                let tag = fori_history::Tag::<H>::parse(&data)?;
                if tag.signatures().next().is_some() || tag.message().windows(11).any(|part| part == b"-----BEGIN ") {
                    return Err(Error::unsupported("signed merge tag"));
                }
                id = fori_history::peel(objects, id, fori_history::Peel::To(ObjectKind::Commit), &mut data)?.0;
            }
            _ => return Err(Error::invalid("invalid merge head")),
        }
        parents.push(id);
    }
    if super::resume::read(&ctx.repo.layout.git_dir, "MERGE_MODE")?.as_deref() == Some(b"no-ff") {
        return Ok(parents);
    }
    let mut history = crate::ranges::history(ctx, objects)?;
    // Like merge-base --independent, keep maximal parents in input order.
    let options = fori_history::Options { order: fori_history::Order::Topo, maximal_only: true, ..Default::default() };
    let mut tips = history.walk(&parents, options)?.collect::<Result<std::collections::HashSet<_>>>()?;
    parents.retain(|id| tips.remove(id));
    Ok(parents)
}

pub(crate) fn merge<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &dyn RefStore<H>,
    upkeep: Option<commit::Auto>,
    quiet: bool,
) -> Result<ExitStatus> {
    let git = &ctx.repo.layout.git_dir;
    let path = git.join("MERGE_HEAD");
    if !path.exists() {
        return Err(Error::invalid("There is no merge in progress (MERGE_HEAD missing)."));
    }
    let saved = store
        .resolve(RefName::new(b"MERGE_AUTOSTASH")?)?
        .id
        .map(|id| {
            crate::pull::autostash::check(ctx)?;
            crate::pull::autostash::Saved::resume(ctx, id)
        })
        .transpose()?;
    let raw = crate::bounded::Budget::new(64 * 65).file(&path)?;
    let objects = ctx.objects::<H>()?;
    let tip = store.resolve(RefName::new(b"HEAD")?)?.id.ok_or_else(|| Error::invalid("missing HEAD"))?;
    let parents = merge_parents(ctx, &objects, tip, &raw)?;
    let (tree, _) = plan::preview(ctx, &objects)?;
    let committed = finish(ctx, &objects, store, Kind::Merge(parents, raw), Ready { tip, tree })?;
    if committed.is_some() {
        if let Some(auto) = upkeep {
            auto.notify::<H>(ctx, quiet);
        }
        if let Some(saved) = saved {
            saved.apply(ctx)?;
        }
    }
    Ok(if committed.is_some() { ExitStatus::Success } else { ExitStatus::Failure })
}

// Git wt-status.c:wt_status_append_cut_line. A conflicting merge may
// already have inserted this separator ahead of the conflict list.
const CUT: &[u8] = b"# ------------------------ >8 ------------------------\n";

pub(super) fn append_cut(text: &mut Vec<u8>) {
    text.extend_from_slice(CUT);
    text.extend_from_slice(b"# Do not modify or remove the line above.\n# Everything below it will be ignored.\n");
}

fn cut_at(text: &[u8]) -> usize {
    text.split_inclusive(|&b| b == b'\n').take_while(|&line| line != CUT).map(<[u8]>::len).sum()
}

fn template<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    tip: Id<H>,
    branch: &[u8],
    scissors: bool,
    text: &mut Vec<u8>,
) -> Result<()> {
    if !ctx.repo.config.boolean("commit.status", true)? {
        return Ok(());
    }
    if editor::comment(ctx)? != b"#" {
        return Err(Error::unsupported("custom merge template comments"));
    }
    // Editor instructions from Git builtin/commit.c and wt-status.c.
    if scissors && cut_at(text) == text.len() {
        append_cut(text);
    }
    text.extend_from_slice(b"#\n# It looks like you may be committing a merge.\n# If this is not correct, please run\n#\tgit update-ref -d MERGE_HEAD\n# and try again.\n\n\n");
    if !scissors {
        text.extend_from_slice(b"# Please enter the commit message for your changes. Lines starting\n# with '#' will be ignored, and an empty message aborts the commit.\n");
    }
    text.extend_from_slice(b"#\n# ");
    if let Some(name) = branch.strip_prefix(b"refs/heads/") {
        text.extend_from_slice(b"On branch ");
        text.extend_from_slice(name);
    } else {
        let refs = crate::revision::refs::<H>(&ctx.repo.layout)?;
        let label = crate::branch::detached(ctx, &*refs, objects, tip)?;
        let heading =
            label.strip_prefix(b"(").and_then(|s| s.strip_suffix(b")")).filter(|s| s.starts_with(b"HEAD detached "));
        text.extend_from_slice(heading.unwrap_or(b"Not currently on any branch."));
    }
    text.extend_from_slice(b"\n# All conflicts fixed but you are still merging.\n#\n");
    append_changes(ctx, objects, Some(tip), text, true, None)
}

pub(super) fn changes<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    tip: Option<Id<H>>,
    text: &mut Vec<u8>,
) -> Result<()> {
    append_changes(ctx, objects, tip, text, false, None)
}

pub(super) fn append_changes<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    tip: Option<Id<H>>,
    text: &mut Vec<u8>,
    merge: bool,
    before_hook: Option<stage::Snapshot<H>>,
) -> Result<()> {
    let image = match before_hook {
        Some(image) => image,
        None => stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?,
    };
    let mode = match ctx.repo.config.get("status.showuntrackedfiles") {
        Some(b"no") => fori_work::Untracked::No,
        Some(b"all") => fori_work::Untracked::All,
        _ => fori_work::Untracked::Normal,
    };
    let sparse = merge && !image.index.is_empty() && ctx.repo.config.boolean("core.sparsecheckout", false)?;
    let scan = if sparse {
        let scan = fori_work::scan(&ctx.repo, &image.index, mode)?;
        let heading = crate::status::sparse_heading(&image, &scan, false)?;
        text.extend_from_slice(b"# ");
        text.extend_from_slice(heading.as_bytes());
        text.extend_from_slice(b"\n#\n");
        Some(scan)
    } else {
        None
    };
    let mut first = true;
    if tip.is_none() {
        text.extend_from_slice(b"#\n# Initial commit\n#\n");
    }
    use crate::diff_tree::options::Detection;
    let config = &ctx.repo.config;
    let key = if config.raw("status.renames").is_some() { "status.renames" } else { "diff.renames" };
    let detection = if config.get(key).is_some_and(|v| v.eq_ignore_ascii_case(b"copies")) {
        Detection::Copies
    } else if config.boolean(key, true)? {
        Detection::Renames
    } else {
        Detection::Off
    };
    let limit = config.integer("status.renamelimit", config.integer("diff.renamelimit", 1000)?)?;
    let mut queue = crate::diff_tree::queue::Queue::default();
    stage::changes(objects, tip, &image.index, false, |change| {
        queue.add(change, false);
        Ok(())
    })?;
    queue.detect(objects, detection, 0, usize::try_from(limit).map_err(|_| Error::invalid("rename limit"))?)?;
    let quote = ctx.repo.config.boolean("core.quotepath", true)?;
    for pair in &queue.pairs {
        if first {
            text.extend_from_slice(b"# Changes to be committed:\n");
            first = false;
        }
        text.extend_from_slice(match pair.status {
            b'R' => b"#\trenamed:    ",
            b'C' => b"#\tcopied:     ",
            b'A' => b"#\tnew file:   ",
            b'D' => b"#\tdeleted:    ",
            b'T' => b"#\ttypechange: ",
            _ => b"#\tmodified:   ",
        });
        if let Some(from) = &pair.from {
            fori_diff::quote_path(text, crate::diff_tree::queue::name(&queue.paths, from.clone())?, quote);
            text.extend_from_slice(b" -> ");
        }
        fori_diff::quote_path(text, crate::diff_tree::queue::name(&queue.paths, pair.path.clone())?, quote);
        text.push(b'\n');
    }
    if !first {
        text.extend_from_slice(b"#\n");
    }
    let scan = match scan {
        Some(scan) => scan,
        None if mode == fori_work::Untracked::No => return Ok(()),
        None => fori_work::scan(&ctx.repo, &image.index, mode)?,
    };
    let mut names = scan.untracked.iter().peekable();
    if names.peek().is_some() {
        text.extend_from_slice(b"# Untracked files:\n");
        for path in names {
            text.extend_from_slice(b"#\t");
            fori_diff::quote_path(text, path, true);
            text.push(b'\n');
        }
        text.extend_from_slice(b"#\n");
    }
    Ok(())
}

pub(super) fn finish<H: HashKind>(
    ctx: &mut Context<'_>,
    objects: &ObjectStore<H>,
    store: &dyn RefStore<H>,
    kind: Kind<H>,
    ready: Ready<H>,
) -> Result<Option<Id<H>>> {
    let Ready { tip, tree } = ready;
    let config = &ctx.repo.config;
    let scissors = matches!(kind, Kind::Merge(..))
        && config.get("commit.cleanup") == Some(b"scissors")
        && editor::comment(ctx)? == b"#";
    if config.boolean("commit.gpgsign", false)?
        || config.get("i18n.commitencoding").is_some()
        || (!scissors && config.get("commit.cleanup").is_some())
    {
        return Err(Error::unsupported("resolution configuration"));
    }
    let head = RefName::new(b"HEAD")?;
    let branch = store.resolve(head)?;
    if branch.id != Some(tip) {
        return Err(Error::invalid("HEAD changed during replay"));
    }
    let old = revision::tree(objects, tip, &mut Vec::new())?;
    let (merge, replay) = match &kind {
        Kind::Merge(_, raw) => (Some(raw.as_slice()), None),
        Kind::Replay(Action::Pick, source) => (None, Some(Replay::Pick(*source))),
        Kind::Replay(Action::Revert, source) => (None, Some(Replay::Revert(*source))),
    };
    let state = CommitState::capture(ctx, store, &branch, merge, replay)?;
    let mut text = crate::effects::message::Message::merge_text(ctx)?;
    let mut parents = std::slice::from_ref(&tip);
    let mut author = config.author()?;
    let committer = config.committer()?;
    let editing = matches!(kind, Kind::Merge(..));
    let action = match kind {
        Kind::Merge(ref next, _) => {
            parents = next;
            template(ctx, objects, tip, &branch.name, scissors, &mut text)?;
            b"commit (merge)".as_slice()
        }
        Kind::Replay(Action::Pick, source) => {
            let mut raw = Vec::new();
            objects.read(&source, &mut raw)?;
            let commit = Commit::<H>::parse(&raw)?;
            author = commit
                .headers()
                .find_map(|h| h.value(b"author"))
                .ok_or_else(|| Error::corrupt("missing author"))?
                .to_vec();
            b"commit (cherry-pick)"
        }
        Kind::Replay(Action::Revert, _) => b"commit",
    };
    let author_env = commit::author_environment(&author)?;
    let rerere = crate::rerere::enabled(ctx)?;
    let candidate = commit::prepare(ctx, objects, false)?;
    if candidate.tree != tree {
        return Err(Error::invalid("index changed during resolution"));
    }
    ctx.author_env = Some(author_env);
    let index = &ctx.repo.layout.index_file;
    if ctx.hook(Hook::PreCommit(index))? == Outcome::Veto {
        return Ok(None);
    }
    let draft = crate::effects::message::Message::replay(ctx, &text)?;
    if draft.prepare_merge(ctx, editing)? == Outcome::Veto {
        return Ok(None);
    }
    if editing {
        draft.edit(ctx, &draft.read()?)?;
    }
    if draft.verify_merge(ctx, editing)? == Outcome::Veto {
        return Ok(None);
    }
    text.clear();
    let mut edited = draft.read()?;
    if scissors {
        edited.truncate(cut_at(&edited));
    }
    editor::strip(&edited, if scissors { None } else { Some(editor::comment(ctx)?) }, &mut text);
    if text.is_empty() {
        eprintln!("Aborting commit due to empty commit message.");
        return Ok(None);
    }
    if let Kind::Merge(_, ref raw) = kind
        && crate::bounded::Budget::new(64 * 65).file(&ctx.repo.layout.git_dir.join("MERGE_HEAD"))? != *raw
    {
        return Err(Error::invalid("MERGE_HEAD changed during commit"));
    }
    let id = record::write(ctx, objects, tree, parents, &author, &text)?;
    let title = message::subject(&text);
    let log = [action, b": ", title].concat();
    let edit = Edit {
        name: head,
        expected: Expected::Id(tip),
        change: Change::Set(id),
        follow: Follow::Dereference,
        message: &log,
    };
    state::commit(ctx, store, edit, &committer, None, state)?;
    if rerere {
        crate::rerere::record::<H>(ctx)?;
    }
    ctx.hook(Hook::PostCommit)?;
    ctx.author_env = None;
    if editing {
        let hex = id.hex();
        let short = revision::abbreviated(objects, id, &hex, revision::minimum(&ctx.repo.config, objects)?)?;
        let name = branch.name.strip_prefix(b"refs/heads/").unwrap_or(b"detached HEAD");
        ctx.line(&[b"[".as_slice(), name, b" ", short, b"] ", title].concat())?;
    } else {
        let date = if matches!(kind, Kind::Replay(Action::Pick, _)) { author.as_slice() } else { b"" };
        record::summary(ctx, objects, Some(old), tree, id, date, title)?;
    }
    Ok(Some(id))
}
