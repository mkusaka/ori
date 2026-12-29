//! A conflict resolution uses commit's ordinary published-index hook path,
//! unlike the fast path for a clean replay or an automatic merge commit.
use super::{Action, Ready, message, plan, record};
use crate::{
    Context, ExitStatus, commit,
    config::editor,
    effects::{
        hooks::{Hook, Outcome},
        refs, sequence as state,
    },
    revision, stage,
};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::Commit;
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};

pub(super) enum Kind<H: HashKind> {
    Merge(Id<H>),
    Replay(Action, Id<H>),
}

pub(crate) fn merge<H: HashKind>(ctx: &mut Context<'_>, store: &dyn RefStore<H>) -> Result<ExitStatus> {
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
    let raw = std::fs::read(&path).map_err(|e| Error::io("read", path, e))?;
    let id = Id::<H>::from_hex(raw.trim_ascii_end()).ok_or_else(|| Error::unsupported("multiple merge heads"))?;
    let objects = ctx.objects::<H>()?;
    let kind = objects.header(&id)?.0;
    if !matches!(kind, ObjectKind::Tag | ObjectKind::Commit) {
        return Err(Error::invalid("invalid merge head"));
    }
    let id = if kind == ObjectKind::Tag {
        let mut raw = Vec::new();
        objects.read(&id, &mut raw)?;
        let tag = fori_history::Tag::<H>::parse(&raw)?;
        if tag.signatures().next().is_some() || tag.message().windows(11).any(|part| part == b"-----BEGIN ") {
            return Err(Error::unsupported("signed merge tag"));
        }
        fori_history::peel(&objects, id, fori_history::Peel::To(ObjectKind::Commit), &mut raw)?.0
    } else {
        id
    };
    let tip = store.resolve(RefName::new(b"HEAD")?)?.id.ok_or_else(|| Error::invalid("missing HEAD"))?;
    let (tree, _) = plan::preview(ctx, &objects)?;
    let committed = finish(ctx, &objects, store, Kind::Merge(id), Ready { tip, tree })?;
    if committed.is_some()
        && let Some(saved) = saved
    {
        saved.apply(ctx)?;
    }
    Ok(if committed.is_some() { ExitStatus::Success } else { ExitStatus::Failure })
}

// Git wt-status.c:wt_status_append_cut_line. A conflicting merge may
// already have inserted this separator ahead of the conflict list.
const CUT: &[u8] = b"# ------------------------ >8 ------------------------\n";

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
    let branch = branch.strip_prefix(b"refs/heads/").ok_or_else(|| Error::unsupported("detached merge template"))?;
    if editor::comment(ctx)? != b"#" {
        return Err(Error::unsupported("custom merge template comments"));
    }
    // Editor instructions from Git builtin/commit.c and wt-status.c.
    if scissors && cut_at(text) == text.len() {
        text.extend_from_slice(CUT);
        text.extend_from_slice(b"# Do not modify or remove the line above.\n# Everything below it will be ignored.\n");
    }
    text.extend_from_slice(b"#\n# It looks like you may be committing a merge.\n# If this is not correct, please run\n#\tgit update-ref -d MERGE_HEAD\n# and try again.\n\n\n");
    if !scissors {
        text.extend_from_slice(b"# Please enter the commit message for your changes. Lines starting\n# with '#' will be ignored, and an empty message aborts the commit.\n");
    }
    text.extend_from_slice(b"#\n# On branch ");
    text.extend_from_slice(branch);
    text.extend_from_slice(b"\n# All conflicts fixed but you are still merging.\n#\n");
    changes(ctx, objects, tip, text)
}

pub(super) fn changes<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    tip: Id<H>,
    text: &mut Vec<u8>,
) -> Result<()> {
    let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let mut first = true;
    stage::changes(objects, Some(tip), &image.index, true, |change| {
        if first {
            text.extend_from_slice(b"# Changes to be committed:\n");
            first = false;
        }
        text.extend_from_slice(match stage::letter(change) {
            b'A' => b"#\tnew file:   ",
            b'D' => b"#\tdeleted:    ",
            b'T' => b"#\ttypechange: ",
            _ => b"#\tmodified:   ",
        });
        fori_diff::quote_path(text, change.path, true);
        text.push(b'\n');
        Ok(())
    })?;
    if !first {
        text.extend_from_slice(b"#\n");
    }
    let mode = match ctx.repo.config.get("status.showuntrackedfiles") {
        Some(b"no") => return Ok(()),
        Some(b"all") => fori_work::Untracked::All,
        _ => fori_work::Untracked::Normal,
    };
    let scan = fori_work::scan(&ctx.repo, &image.index, mode)?;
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
    let scissors = matches!(kind, Kind::Merge(_))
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
    let path = ctx.repo.layout.git_dir.join("MERGE_MSG");
    let mut text = std::fs::read(&path).map_err(|e| Error::io("read", &path, e))?;
    let mut parents = vec![tip];
    let mut author = config.author()?;
    let committer = config.committer()?;
    let editing = matches!(kind, Kind::Merge(_));
    let action = match kind {
        Kind::Merge(next) => {
            parents.push(next);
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
    state::state(ctx, "COMMIT_EDITMSG", &text)?;
    let file = ctx.repo.layout.git_dir.join("COMMIT_EDITMSG");
    let arg = file.strip_prefix(ctx.root()?).unwrap_or(&file).as_os_str();
    if ctx.hook(Hook::PrepareMergeMessage(arg, editing))? == Outcome::Veto {
        return Ok(None);
    }
    let read = || std::fs::read(&file).map_err(|e| Error::io("read", &file, e));
    if editing {
        editor::edit(ctx, "COMMIT_EDITMSG", &read()?)?;
    }
    if ctx.hook(Hook::MergeMessage(arg, editing))? == Outcome::Veto {
        return Ok(None);
    }
    text.clear();
    let mut edited = read()?;
    if scissors {
        edited.truncate(cut_at(&edited));
    }
    editor::strip(&edited, if scissors { None } else { Some(editor::comment(ctx)?) }, &mut text);
    if text.is_empty() {
        eprintln!("Aborting commit due to empty commit message.");
        return Ok(None);
    }
    let id = record::write(ctx, objects, tree, &parents, &author, &text)?;
    let title = message::subject(&text);
    let log = [action, b": ", title].concat();
    let edit = Edit {
        name: head,
        expected: Expected::Id(tip),
        change: Change::Set(id),
        follow: Follow::Dereference,
        message: &log,
    };
    refs::publish_as_then(ctx, store, &[edit], &committer, || {
        if let Kind::Replay(command, _) = kind {
            state::operation_head(ctx, store, command.head(), None)?;
        }
        state::finish_resolution(ctx, store)
    })?;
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
        record::summary(ctx, objects, old, tree, id, date, title)?;
    }
    Ok(Some(id))
}
