//! Plan rewritten history before installing objects and updating references.
mod rewrite;
mod split;
use crate::{Context, ExitStatus, effects::refs, merge, output_error, ranges, revision, stage};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256, hash_object};
use fori_diff::merge::Plan;
use fori_history::{Commit, Options, Order};
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{collections::BTreeMap, ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(PartialEq)]
enum Empty {
    Drop,
    Keep,
    Abort,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Fixup,
    Reword,
    Squash,
    Split,
    Drop,
}

struct Request<'a> {
    action: Action,
    edit: bool,
    name: &'a [u8],
    operands: &'a [&'a [u8]],
    head_only: bool,
    dry: bool,
    empty: Empty,
    signing: Option<&'a [u8]>,
}

fn failure(message: &str) -> Result<ExitStatus> {
    eprintln!("error: {message}");
    Ok(ExitStatus::Negative)
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let [action, args @ ..] = args else { return Err(Error::unsupported("history usage")) };
    let action = match action.as_bytes() {
        b"fixup" => Action::Fixup,
        b"reword" => Action::Reword,
        b"squash" => Action::Squash,
        b"split" => Action::Split,
        b"drop" => Action::Drop,
        _ => return Err(Error::unsupported("history operation")),
    };
    let mut edit = true;
    let mut head_only = false;
    let mut dry = false;
    let mut signing = ctx.repo.config.boolean("commit.gpgsign", false)?.then(Vec::new);
    let mut empty = Empty::Drop;
    let mut operands = Vec::new();
    let mut flags = true;
    for arg in args {
        match arg.as_bytes() {
            b"--" if flags => flags = false,
            b"-n" | b"--dry-run" if flags => dry = true,
            b"--no-dry-run" if flags => dry = false,
            b"--update-refs=head" if flags => head_only = true,
            b"--update-refs=branches" if flags => head_only = false,
            b"-e" | b"--edit" if flags && action == Action::Squash => edit = true,
            b"--no-edit" if flags && action == Action::Squash => edit = false,
            b"--empty=keep" if flags && matches!(action, Action::Fixup | Action::Drop) => empty = Empty::Keep,
            b"--empty=drop" if flags && matches!(action, Action::Fixup | Action::Drop) => empty = Empty::Drop,
            b"--empty=abort" if flags && matches!(action, Action::Fixup | Action::Drop) => empty = Empty::Abort,
            word if flags && word.starts_with(b"--empty=") && matches!(action, Action::Fixup | Action::Drop) => {
                return failure(&format!("unrecognized --empty value: {}", String::from_utf8_lossy(&word[8..])));
            }
            word if flags && word.starts_with(b"-") => match crate::sequence::signing_option(word) {
                Some(value) => signing = value,
                None => return Err(Error::unsupported("history option")),
            },
            word => operands.push(word),
        }
    }
    let Some(&name) = operands.first() else {
        return failure(match action {
            Action::Squash => "command expects a revision range",
            Action::Split => "command expects a committish",
            _ => "command expects a single revision",
        });
    };
    if !matches!(action, Action::Squash | Action::Split) && operands.len() != 1 {
        return failure("command expects a single revision");
    }
    if action == Action::Fixup && ctx.repo.layout.worktree.is_none() {
        return failure("cannot run fixup in a bare repository");
    }
    if ctx.repo.config.get("i18n.commitencoding").is_some() {
        return Err(Error::unsupported("encoded history rewrite"));
    }
    let signing = signing.as_deref();
    let req = Request { action, edit, name, operands: &operands, head_only, dry, empty, signing };
    match ctx.repo.layout.format {
        Format::Sha1 => req.execute::<Sha1>(ctx),
        Format::Sha256 => req.execute::<Sha256>(ctx),
    }
}

/// Read a commit as Git's rewrite reuses it: in UTF-8 and without the header.
/// Only UTF-8 and Latin-1 are supported.
fn read_commit<H: HashKind>(store: &ObjectStore<H>, id: &Id<H>, raw: &mut Vec<u8>) -> Result<()> {
    raw.clear();
    store.read(id, raw)?;
    let Some(encoding) = Commit::<H>::parse(raw)?.encoding().map(<[u8]>::to_vec) else { return Ok(()) };
    if ![b"utf-8".as_slice(), b"utf8", b"iso-8859-1", b"latin1"].iter().any(|n| encoding.eq_ignore_ascii_case(n)) {
        return Err(Error::unsupported("history rewrite of this commit encoding"));
    }
    let mut buf = Vec::new();
    let converted = crate::log::Encoding::parse(b"UTF-8")?.convert(Some(&encoding), raw, &mut buf)?;
    if Commit::<H>::parse(converted)?.encoding().is_some() {
        return Err(Error::unsupported("history rewrite of an invalid commit encoding"));
    }
    *raw = converted.to_vec();
    Ok(())
}

/// A failed signer leaves everything unchanged; Git names what it was writing.
fn unsigned(error: &Error, what: &str) -> Result<ExitStatus> {
    eprintln!("error: {error}\nerror: {what}");
    Ok(ExitStatus::Code(255))
}

fn queue<H: HashKind>(
    (ctx, signing): (&Context<'_>, Option<&[u8]>),
    commits: &mut Vec<(Id<H>, Vec<u8>)>,
    author: &Commit<'_, H>,
    tree: Id<H>,
    parents: impl IntoIterator<Item = Id<H>>,
    text: &[u8],
    committer: &[u8],
) -> Result<Id<H>> {
    let mut body = crate::replay::headers(author, tree, parents, None, committer)?;
    body.extend_from_slice(text);
    if let Some(key) = signing {
        crate::sequence::sign::<H>(ctx, &mut body, key)?;
    }
    let id = hash_object(ObjectKind::Commit, &body)?;
    commits.push((id, body));
    Ok(id)
}

impl Request<'_> {
    fn execute<H: HashKind>(&self, ctx: &mut Context<'_>) -> Result<ExitStatus> {
        let store = ctx.objects::<H>()?;
        let (original, range) = if self.action == Action::Squash {
            match rewrite::squash_range(ctx, &store, self.operands) {
                Err(error) if matches!(error.reason(), Reason::Invalid(_)) => return failure(&error.to_string()),
                result => result?,
            }
        } else {
            match ranges::commit(ctx, &store, self.name) {
                Ok(id) => (id, Vec::new()),
                Err(e) if matches!(e.reason(), Reason::Unsupported(_)) => return Err(e),
                Err(_) => return failure(&format!("commit cannot be found: {}", String::from_utf8_lossy(self.name))),
            }
        };
        let head = revision::head::<H>(&ctx.repo.layout)?;
        let Some(tip) = head.id else { return failure("cannot look up HEAD") };
        let mut scratch = Vec::new();
        let disk = revision::tree(&store, tip, &mut scratch)?;
        let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let staged = stage::PrivateTrees { store: stage::Store(&store), trees: Default::default(), blobs: None };
        let index_tree = if self.action == Action::Fixup {
            if image.index.conflicts().next().is_some() || image.index.extension(b"sdir").is_some() {
                return Err(Error::unsupported("history fixup with unmerged or sparse index"));
            }
            let tree = fori_diff::trees_from_index(&staged, &image.index)?;
            if tree == disk {
                return failure("nothing to fixup: no staged changes");
            }
            tree
        } else {
            disk
        };
        let mut history = ranges::history(ctx, &store)?;
        let mut branches = BTreeMap::new();
        if self.head_only {
            if !history.is_ancestor(original, tip)? {
                return failure("rewritten commit must be an ancestor of HEAD when using --update-refs=head");
            }
            // Replay resolves the descendant HEAD to its branch. A direct
            // rewrite at the selected commit queues HEAD itself instead.
            branches.insert(if tip == original { b"HEAD".to_vec() } else { head.name.clone() }, tip);
        } else {
            ranges::ref_pages(&*revision::refs::<H>(&ctx.repo.layout)?, b"refs/heads/", |page| {
                for row in page.rows() {
                    branches.insert(row.name.to_vec(), row.id);
                }
                Ok(())
            })?;
            if head.name == b"HEAD" {
                branches.insert(head.name.clone(), tip);
            }
        }
        if self.action == Action::Squash && !self.head_only {
            let mut blocked = Vec::new();
            for (name, &id) in &branches {
                if name != b"HEAD"
                    && id != original
                    && history.is_ancestor(range[0], id)?
                    && !history.is_ancestor(original, id)?
                {
                    blocked.push(String::from_utf8_lossy(name.strip_prefix(b"refs/heads/").unwrap_or(name)));
                }
            }
            if !blocked.is_empty() {
                let result = failure(&format!(
                    "the following branches cannot be rewritten as descendants of the squashed commit:\n  {}",
                    blocked.join("\n  ")
                ));
                if ctx.repo.config.boolean("advice.historyupdaterefs", true)? {
                    eprintln!(
                        "hint: Use --update-refs=head to rewrite only the current branch and leave such branches untouched."
                    );
                }
                return result;
            }
        }
        let mut tips = Vec::new();
        for id in branches.values() {
            if history.is_ancestor(original, *id)? {
                tips.push(*id);
            }
        }
        if tips.is_empty() {
            return Err(Error::unsupported("history rewrite without descendant branches"));
        }
        let opts = Options { order: Order::Topo, reverse: true, full_history: true, ..Default::default() };
        let mut pending = Plan::<H> { trees: staged.trees.into_inner(), ..Default::default() };
        let changes_trees = matches!(self.action, Action::Fixup | Action::Drop);
        let settings = changes_trees.then(|| merge::settings(&ctx.repo.config)).transpose()?;
        let mut raw = Vec::new();
        let mut rewritten = BTreeMap::new();
        let mut commits = Vec::new();
        let mut order = Vec::new();
        let committer = ctx.repo.config.committer()?;
        let descendants = history.excluding(&tips, &[original], opts)?.collect::<Result<Vec<_>>>()?;
        if !changes_trees {
            // Refuse an unsupported descendant before the editor can see a draft.
            for &id in &descendants {
                read_commit(&store, &id, &mut raw)?;
                let commit = Commit::<H>::parse(&raw)?;
                if commit.parents().count() != 1 {
                    return failure("replaying merge commits is not supported yet!");
                }
            }
        }
        if !changes_trees {
            let mut first = Vec::new();
            read_commit(&store, range.first().unwrap_or(&original), &mut first)?;
            read_commit(&store, &original, &mut raw)?;
            let author = Commit::<H>::parse(&first)?;
            let tree = Commit::<H>::parse(&raw)?.tree;
            let parent = author.parents().next();
            let text = author.message().trim_ascii_start();
            let new = match self.action {
                Action::Reword => {
                    let message = rewrite::edit_message(ctx, &store, "reworded", parent, tree, text.to_vec())?;
                    match queue(
                        (ctx, self.signing),
                        &mut commits,
                        &author,
                        tree,
                        author.parents(),
                        &message,
                        &committer,
                    ) {
                        Ok(id) => id,
                        Err(e) => return unsigned(&e, "failed writing reworded commit"),
                    }
                }
                Action::Squash => {
                    let text = match rewrite::squash_message(ctx, &store, &range, self.edit)? {
                        Ok(text) => text,
                        Err(refused) => {
                            eprintln!("error: {refused}");
                            return Ok(ExitStatus::Code(255));
                        }
                    };
                    let message = if self.edit {
                        rewrite::edit_message(ctx, &store, "squash", parent, tree, text)?
                    } else {
                        text
                    };
                    match queue(
                        (ctx, self.signing),
                        &mut commits,
                        &author,
                        tree,
                        author.parents(),
                        &message,
                        &committer,
                    ) {
                        Ok(id) => id,
                        Err(e) => return unsigned(&e, "failed writing squashed commit"),
                    }
                }
                Action::Split => {
                    if author.parents().count() > 1 {
                        return failure("cannot split up merge commit");
                    }
                    let base = parent.map(|p| revision::tree(&store, p, &mut scratch)).transpose()?;
                    let part = match split::select(ctx, &store, (base, tree), &self.operands[1..], &mut pending) {
                        Err(error) if matches!(error.reason(), Reason::Invalid(_)) => {
                            return failure(&error.to_string());
                        }
                        part => part?,
                    };
                    let materialized = stage::Store(&store).materialize(ctx)?;
                    let source = merge::preflight::Proposed { trees: &materialized, plan: Some(&pending) };
                    let mut parent = None;
                    for (old, new) in [(base, part), (Some(part), tree)] {
                        let message = rewrite::edit_trees(ctx, &source, "split-out", old, new, text.to_vec())?;
                        let parents = parent.map_or_else(|| author.parents().collect::<Vec<_>>(), |p| vec![p]);
                        let what = if parent.is_none() {
                            "failed writing first commit"
                        } else {
                            "failed writing second commit"
                        };
                        parent = Some(
                            match queue((ctx, self.signing), &mut commits, &author, new, parents, &message, &committer)
                            {
                                Ok(id) => id,
                                Err(e) => return unsigned(&e, what),
                            },
                        );
                    }
                    parent.ok_or_else(|| Error::invalid("missing split result"))?
                }
                _ => return Err(Error::invalid("unexpected history rewrite action")),
            };
            rewritten.insert(original, (new, tree));
        }
        let mut integrate =
            changes_trees.then(|| merge::replay_trees(&ctx.repo, &store, &image.index, disk)).transpose()?;
        for id in changes_trees.then_some(original).into_iter().chain(descendants) {
            read_commit(&store, &id, &mut raw)?;
            let commit = Commit::<H>::parse(&raw)?;
            let mut parents = commit.parents();
            let parent = parents.next();
            if (id != original || changes_trees) && parents.next().is_some() {
                if id == original && self.action == Action::Drop {
                    return failure(&format!("cannot drop merge commit: {}", String::from_utf8_lossy(self.name)));
                }
                return failure("replaying merge commits is not supported yet!");
            }
            if id == original && self.action == Action::Drop {
                let Some(parent) = parent else {
                    return failure(&format!(
                        "cannot drop root commit {}: it has no parent to replay onto",
                        String::from_utf8_lossy(self.name)
                    ));
                };
                let tree = revision::tree(&store, parent, &mut scratch)?;
                rewritten.insert(id, (parent, tree));
                continue;
            }
            if !changes_trees {
                let Some(&(new, _)) = parent.as_ref().and_then(|p| rewritten.get(p)) else {
                    return Err(Error::unsupported("nonlinear history rewrite"));
                };
                let new = match queue(
                    (ctx, self.signing),
                    &mut commits,
                    &commit,
                    commit.tree,
                    Some(new),
                    commit.message().trim_ascii_start(),
                    &committer,
                ) {
                    Ok(id) => id,
                    Err(e) => return unsigned(&e, "failed to write commit object"),
                };
                rewritten.insert(id, (new, commit.tree));
                order.push(id);
                continue;
            }
            let before = match parent {
                Some(p) => revision::tree(&store, p, &mut scratch)?,
                None => hash_object(ObjectKind::Tree, b"")?,
            };
            let (onto, ours, trees) = if id == original {
                (parent, before, [disk, commit.tree, index_tree])
            } else {
                let Some(&(new, tree)) = parent.as_ref().and_then(|p| rewritten.get(p)) else {
                    return Err(Error::unsupported("nonlinear history fixup"));
                };
                (Some(new), tree, [before, tree, commit.tree])
            };
            let (merge, settings) = integrate
                .as_mut()
                .zip(settings.as_ref())
                .ok_or_else(|| Error::invalid("missing history replay planner"))?;
            let merged = merge(trees, settings, &pending)?;
            if !merged.plan.clean() {
                if id == original {
                    return failure("fixup would produce conflicts; aborting");
                }
                return failure("failed replaying descendants: history descendant conflict");
            }
            let tree = merged.root;
            let becomes_empty = tree == ours && (id == original || before != commit.tree);
            let new = if becomes_empty && self.empty != Empty::Keep {
                if self.empty == Empty::Abort {
                    if id != original {
                        return failure(&format!("commit {id} became empty after replay"));
                    }
                    return failure(&format!("fixup makes commit {} empty", String::from_utf8_lossy(self.name)));
                }
                let Some(parent) = onto else {
                    return failure(&format!(
                        "cannot drop root commit {}: it has no parent to replay onto",
                        String::from_utf8_lossy(self.name)
                    ));
                };
                parent
            } else {
                let text = commit.message().trim_ascii_start();
                let new = match queue((ctx, self.signing), &mut commits, &commit, tree, onto, text, &committer) {
                    Ok(id) => id,
                    Err(e) if id == original => return unsigned(&e, "failed writing fixed-up commit"),
                    Err(e) => return unsigned(&e, "failed to write commit object"),
                };
                pending.trees.extend(merged.plan.trees);
                pending.blobs.extend(merged.plan.blobs);
                new
            };
            rewritten.insert(id, (new, tree));
            if id != original {
                order.push(id);
            }
        }
        drop(integrate);
        order.push(original);
        let checkout = if self.action == Action::Drop && ctx.repo.layout.worktree.is_some() {
            rewritten.get(&tip).copied().filter(|&(_, tree)| tree != disk)
        } else {
            None
        };
        if let Some((_, tree)) = checkout
            && !rewrite::drop_safe(ctx, &store, &image, [disk, tree], &pending)?
        {
            return failure("dropping this commit would overwrite local changes; aborting");
        }
        let prefix = match self.action {
            Action::Fixup => b"fixup: updating ".as_slice(),
            Action::Reword => b"reword: updating ",
            Action::Squash => b"squash: updating ",
            Action::Split => b"split: updating ",
            Action::Drop => b"drop: dropping ",
        };
        let message = if self.action == Action::Squash {
            [prefix, &self.operands.join(&b' ')].concat()
        } else {
            [prefix, self.name].concat()
        };
        let mut edits = Vec::new();
        for old in order {
            let &(new, _) = rewritten.get(&old).ok_or_else(|| Error::corrupt("missing rewritten commit"))?;
            for (name, id) in branches.iter().rev() {
                if *id == old {
                    edits.push(Edit {
                        name: RefName::new(name)?,
                        expected: Expected::Id(old),
                        change: Change::Set(new),
                        follow: Follow::Dereference,
                        message: &message,
                    });
                }
            }
        }
        let refs = refs::store::<H>(ctx)?;
        merge::install(&store, &pending)?;
        for (id, body) in commits {
            if store.write(ObjectKind::Commit, &body)? != id {
                return Err(Error::corrupt("history commit id mismatch"));
            }
        }
        if self.dry {
            for edit in edits {
                if let (Expected::Id(old), Change::Set(new)) = (edit.expected, edit.change) {
                    ctx.out
                        .write_all(b"update ")
                        .and_then(|()| ctx.out.write_all(edit.name.as_bytes()))
                        .and_then(|()| writeln!(ctx.out, " {new} {old}"))
                        .map_err(output_error)?;
                }
            }
        } else {
            refs::publish_with(ctx, &*refs, &edits, false, || {
                if self.action != Action::Fixup && revision::head::<H>(&ctx.repo.layout)? != head {
                    return Err(Error::invalid("HEAD changed during history rewrite"));
                }
                if let Some((_, tree)) = checkout
                    && !rewrite::drop_safe(ctx, &store, &image, [disk, tree], &pending)?
                {
                    return Err(Error::invalid("dropping this commit would overwrite local changes; aborting"));
                }
                Ok(())
            })?;
            if let Some((new, tree)) = checkout {
                let verify = || {
                    let current = revision::head::<H>(&ctx.repo.layout)?;
                    if current.name != head.name
                        || current.id != Some(new)
                        || !image.unchanged(&ctx.repo.layout.index_file)
                    {
                        return Err(Error::invalid("HEAD or index changed during history drop"));
                    }
                    Ok(())
                };
                use crate::switch::{self, Ignored, Operation};
                let status = switch::protected_transition(
                    ctx,
                    &store,
                    [disk, tree],
                    (Operation::Checkout, Ignored::Preserve),
                    Some(&verify),
                )
                .inspect_err(|_| {
                    eprintln!("hint: History drop updated refs; inspect the worktree before retrying.");
                })?;
                if !status {
                    return failure(&format!("could not update working tree to new commit {new}"));
                }
            }
        }
        Ok(ExitStatus::Success)
    }
}
