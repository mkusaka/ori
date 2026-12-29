//! Rewrite staged changes into an existing commit, replaying its descendants
//! in memory before installing objects and applying a single ref transaction.
use crate::{Context, ExitStatus, effects::refs, merge, output_error, ranges, revision, stage};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256, hash_object};
use fori_diff::{PublishTrees, ReadTrees, merge::Plan};
use fori_history::{Commit, Options, Order};
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{cell::RefCell, collections::BTreeMap, ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(PartialEq)]
enum Empty {
    Drop,
    Keep,
    Abort,
}
struct Fixup<'a> {
    name: &'a [u8],
    head_only: bool,
    dry: bool,
    empty: Empty,
}

fn failure(message: &str) -> Result<ExitStatus> {
    eprintln!("error: {message}");
    Ok(ExitStatus::Negative)
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let [action, args @ ..] = args else { return Err(Error::unsupported("history usage")) };
    if action != "fixup" {
        return Err(Error::unsupported("history operation"));
    }
    let mut head_only = false;
    let mut dry = false;
    let mut sign = ctx.repo.config.boolean("commit.gpgsign", false)?;
    let mut empty = Empty::Drop;
    let mut operands = Vec::new();
    let mut flags = true;
    for arg in args {
        match arg.as_bytes() {
            b"--" if flags => flags = false,
            b"-n" | b"--dry-run" if flags => dry = true,
            b"--no-dry-run" if flags => dry = false,
            b"--no-gpg-sign" if flags => sign = false,
            b"--update-refs=head" if flags => head_only = true,
            b"--update-refs=branches" if flags => head_only = false,
            b"--empty=keep" if flags => empty = Empty::Keep,
            b"--empty=drop" if flags => empty = Empty::Drop,
            b"--empty=abort" if flags => empty = Empty::Abort,
            word if flags && word.starts_with(b"-") => return Err(Error::unsupported("history fixup option")),
            word => operands.push(word),
        }
    }
    let [name] = operands.as_slice() else { return failure("command expects a single revision") };
    if ctx.repo.layout.worktree.is_none() {
        return failure("cannot run fixup in a bare repository");
    }
    if sign || ctx.repo.config.get("i18n.commitencoding").is_some() {
        return Err(Error::unsupported("signed or encoded history rewrite"));
    }
    let req = Fixup { name, head_only, dry, empty };
    match ctx.repo.layout.format {
        Format::Sha1 => req.execute::<Sha1>(ctx),
        Format::Sha256 => req.execute::<Sha256>(ctx),
    }
}

// The staged side has to be readable by the merge without making loose
// trees visible if a later descendant requires an unsupported operation.
struct Staged<'a, H: HashKind> {
    store: stage::Store<'a, H>,
    trees: RefCell<BTreeMap<Id<H>, Vec<u8>>>,
}
impl<H: HashKind> ReadTrees<H> for Staged<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        self.store.read_tree(id, out)
    }
}
impl<H: HashKind> PublishTrees<H> for Staged<'_, H> {
    fn verify(&self, ids: &[Id<H>]) -> Result<()> {
        self.store.verify(ids)
    }
    fn store(&self, data: &[u8]) -> Result<Id<H>> {
        let id = hash_object::<H>(ObjectKind::Tree, data)?;
        self.trees.borrow_mut().entry(id).or_insert_with(|| data.to_vec());
        Ok(id)
    }
}

impl Fixup<'_> {
    fn execute<H: HashKind>(&self, ctx: &mut Context<'_>) -> Result<ExitStatus> {
        let store = ctx.objects::<H>()?;
        let original = match ranges::commit(ctx, &store, self.name) {
            Ok(id) => id,
            Err(e) if matches!(e.reason(), Reason::Unsupported(_)) => return Err(e),
            Err(_) => return failure(&format!("commit cannot be found: {}", String::from_utf8_lossy(self.name))),
        };
        let head = revision::head::<H>(&ctx.repo.layout)?;
        let Some(tip) = head.id else { return failure("cannot look up HEAD") };
        let mut scratch = Vec::new();
        let disk = revision::tree(&store, tip, &mut scratch)?;
        let image = stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if image.index.conflicts().next().is_some() || image.index.extension(b"sdir").is_some() {
            return Err(Error::unsupported("history with unmerged or sparse index"));
        }
        let staged = Staged { store: stage::Store(&store), trees: RefCell::default() };
        let index_tree = fori_diff::trees_from_index(&staged, &image.index)?;
        if index_tree == disk {
            return failure("nothing to fixup: no staged changes");
        }
        let mut history = ranges::history(ctx, &store)?;
        let mut branches = BTreeMap::new();
        if self.head_only {
            if !history.is_ancestor(original, tip)? {
                return failure("rewritten commit must be an ancestor of HEAD when using --update-refs=head");
            }
            // Replay resolves the descendant HEAD to its branch. A direct
            // rewrite at the selected commit queues HEAD itself instead.
            branches.insert(if tip == original { b"HEAD".to_vec() } else { head.name }, tip);
        } else {
            ranges::ref_pages(&*revision::refs::<H>(&ctx.repo.layout)?, b"refs/heads/", |page| {
                for row in page.rows() {
                    branches.insert(row.name.to_vec(), row.id);
                }
                Ok(())
            })?;
            if head.name == b"HEAD" {
                branches.insert(head.name, tip);
            }
        }
        let mut tips = Vec::new();
        for id in branches.values() {
            if history.is_ancestor(original, *id)? {
                tips.push(*id);
            }
        }
        if tips.is_empty() {
            return Err(Error::unsupported("history fixup without descendant branches"));
        }
        let opts = Options { order: Order::Topo, reverse: true, full_history: true, ..Default::default() };
        let mut pending = Plan::<H> { trees: staged.trees.into_inner(), ..Default::default() };
        let settings = merge::settings(&ctx.repo.config)?;
        let mut integrate = merge::replay_trees(&ctx.repo, &store, &image.index, disk)?;
        let mut raw = Vec::new();
        let mut rewritten = BTreeMap::new();
        let mut commits = Vec::new();
        let mut order = Vec::new();
        let committer = ctx.repo.config.committer()?;
        let descendants = history.excluding(&tips, &[original], opts)?;
        for item in std::iter::once(Ok(original)).chain(descendants) {
            let id = item?;
            store.read(&id, &mut raw)?;
            let commit = Commit::<H>::parse(&raw)?;
            let mut parents = commit.parents();
            let parent = parents.next();
            if parents.next().is_some() || commit.encoding().is_some() {
                return Err(Error::unsupported("merge or encoded commit in history fixup"));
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
            let merged = integrate(trees, &settings, &pending)?;
            if !merged.plan.clean() {
                if id == original {
                    return failure("fixup would produce conflicts; aborting");
                }
                return Err(Error::unsupported("history descendant conflict"));
            }
            let tree = merged.root;
            let becomes_empty = tree == ours && (id == original || before != commit.tree);
            let new = if becomes_empty && self.empty != Empty::Keep {
                if self.empty == Empty::Abort {
                    if id != original {
                        return Err(Error::unsupported("history empty descendant"));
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
                let mut body = crate::replay::headers(&commit, tree, onto, None, &committer)?;
                body.extend_from_slice(commit.message().trim_ascii_start());
                let new = hash_object(ObjectKind::Commit, &body)?;
                commits.push((new, body));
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
        let message = [b"fixup: updating ".as_slice(), self.name].concat();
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
            refs::publish(ctx, &*refs, &edits, false)?;
        }
        Ok(ExitStatus::Success)
    }
}
