//! In-core replay: plan all trees and commits before installing any object.
//! The index and worktree are never destinations, even for a checked-out ref.
use crate::{Context, ExitStatus, effects::refs, merge, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_history::{Commit, Options, Order};
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    os::unix::ffi::OsStrExt,
};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Onto,
    Advance,
    Revert,
}
impl Mode {
    fn flag(self) -> &'static str {
        match self {
            Self::Onto => "--onto",
            Self::Advance => "--advance",
            Self::Revert => "--revert",
        }
    }
}
struct Request<'a> {
    mode: Mode,
    base: &'a [u8],
    target: Option<&'a [u8]>,
    print: bool,
    linear: bool,
    contained: bool,
    args: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut iter = args.iter().map(|s| s.as_bytes());
    let (mut mode, mut target, mut action) = (None, None, None);
    let (mut linear, mut contained) = (false, false);
    let mut revisions = Vec::new();
    while let Some(arg) = iter.next() {
        if !arg.starts_with(b"-") {
            revisions.push(arg);
            continue;
        }
        let mut parts = arg.splitn(2, |&b| b == b'=');
        let flag = parts.next().unwrap_or_default();
        let mut value =
            || parts.next().or_else(|| iter.next()).ok_or_else(|| Error::invalid("missing replay argument"));
        match flag {
            b"--onto" | b"--advance" | b"--revert" => {
                let which = match flag {
                    b"--onto" => Mode::Onto,
                    b"--advance" => Mode::Advance,
                    _ => Mode::Revert,
                };
                if let Some((previous, _)) = mode.replace((which, value()?))
                    && previous != which
                {
                    return Err(Error::invalid(format!(
                        "options '{}' and '{}' cannot be used together",
                        previous.flag(),
                        which.flag()
                    )));
                }
            }
            b"--ref" => target = Some(value()?),
            b"--ref-action" => action = Some(value()?),
            b"--linearize" if flag == arg => linear = true,
            b"--contained" if flag == arg => contained = true,
            _ => return Err(Error::unsupported("replay revision option")),
        }
    }
    let Some((mode, base)) = mode else {
        eprintln!(
            "error: exactly one of --onto, --advance, or --revert is required\nusage: git replay [<options>] <revision-range>"
        );
        return Ok(ExitStatus::Usage);
    };
    if contained && (mode != Mode::Onto || target.is_some() || linear) {
        let other = if linear {
            "--linearize"
        } else if target.is_some() {
            "--ref"
        } else {
            mode.flag()
        };
        return Err(Error::invalid(format!("options '{other}' and '--contained' cannot be used together")));
    }
    let print = match action.or_else(|| ctx.repo.config.get("replay.refaction")) {
        None | Some(b"update") => false,
        Some(b"print") => true,
        Some(v) => {
            return Err(Error::invalid(format!(
                "invalid {} value: '{}'",
                if action.is_some() { "--ref-action" } else { "replay.refAction" },
                String::from_utf8_lossy(v)
            )));
        }
    };
    let req = Request { mode, base, target, print, linear, contained, args: revisions };
    match ctx.repo.layout.format {
        Format::Sha1 => req.execute::<Sha1>(ctx),
        Format::Sha256 => req.execute::<Sha256>(ctx),
    }
}

#[derive(Default)]
struct Selection<H: HashKind> {
    tips: Vec<Id<H>>,
    exclude: Vec<Id<H>>,
    branches: BTreeMap<Vec<u8>, Id<H>>,
}
impl<H: HashKind> Selection<H> {
    fn gather(ctx: &Context<'_>, store: &ObjectStore<H>, req: &Request<'_>) -> Result<Self> {
        let mut selection = Self::default();
        for &arg in &req.args {
            if let Some(name) = arg.strip_prefix(b"^") {
                selection.exclude.push(ranges::commit(ctx, store, name)?);
                continue;
            }
            let mut name = arg;
            if let Some(i) = arg.windows(2).position(|w| w == b"..") {
                let (left, right) = arg.split_at(i);
                if right.starts_with(b"...") {
                    return Err(Error::unsupported("symmetric replay range"));
                }
                selection.exclude.push(ranges::commit(ctx, store, if left.is_empty() { b"HEAD" } else { left })?);
                name = right.strip_prefix(b"..").filter(|n| !n.is_empty()).unwrap_or(b"HEAD");
            }
            let single = name.strip_suffix(b"^!");
            name = single.unwrap_or(name);
            let id = ranges::commit(ctx, store, name)?;
            selection.tips.push(id);
            if single.is_some() {
                let mut raw = Vec::new();
                store.read(&id, &mut raw)?;
                selection.exclude.extend(Commit::<H>::parse(&raw)?.parents());
            }
            if let Some(branch) = revision::resolve::<H>(ctx, name)?.name
                && (branch.starts_with(b"refs/heads/") || branch == b"HEAD")
            {
                selection.branches.insert(branch, id);
            }
        }
        if selection.tips.is_empty() {
            return Err(Error::invalid("need some commits to replay"));
        }
        if req.mode != Mode::Onto && selection.tips.len() > 1 {
            return Err(Error::invalid(format!(
                "'{}' cannot be used with multiple revision ranges because the ordering would be ill-defined",
                req.mode.flag()
            )));
        }
        if req.contained {
            ranges::ref_pages(&*revision::refs::<H>(&ctx.repo.layout)?, b"refs/heads/", |page| {
                for row in page.rows() {
                    selection.branches.insert(row.name.to_vec(), row.id);
                }
                Ok(())
            })?;
            let head = revision::head::<H>(&ctx.repo.layout)?;
            if head.name == b"HEAD"
                && let Some(id) = head.id
            {
                selection.branches.insert(head.name, id);
            }
        }
        Ok(selection)
    }
}

// Git replay writes each completed pick before examining the next one.
// An ordinary replay failure retains that prefix, but publishes no refs.
fn install_picks<H: HashKind>(
    store: &ObjectStore<H>,
    pending: &fori_diff::merge::Plan<H>,
    commits: Vec<(Id<H>, Vec<u8>)>,
) -> Result<()> {
    merge::install(store, pending)?;
    for (id, body) in commits {
        if store.write(ObjectKind::Commit, &body)? != id {
            return Err(Error::corrupt("replay commit id mismatch"));
        }
    }
    Ok(())
}

struct Update<H: HashKind> {
    name: Vec<u8>,
    old: Id<H>,
    new: Id<H>,
}
impl Request<'_> {
    fn execute<H: HashKind>(&self, ctx: &mut Context<'_>) -> Result<ExitStatus> {
        let store = ctx.objects::<H>()?;
        let selection = Selection::gather(ctx, &store, self)?;
        if selection.branches.len() > 1 && (self.linear || self.target.is_some()) {
            eprintln!(
                "error: {}",
                if self.linear {
                    "'--linearize' cannot be used with multiple branches"
                } else {
                    "'--ref' cannot be used with multiple revision ranges"
                }
            );
            return Ok(ExitStatus::Failure);
        }
        let base = ranges::commit(ctx, &store, self.base).map_err(|_| {
            Error::invalid(format!(
                "'{}' is not a valid commit-ish for {}",
                String::from_utf8_lossy(self.base),
                self.mode.flag()
            ))
        })?;
        let mut dest = None;
        if self.mode != Mode::Onto {
            let name = revision::resolve::<H>(ctx, self.base)?
                .name
                .ok_or_else(|| Error::invalid(format!("argument to {} must be a reference", self.mode.flag())))?;
            dest = Some((name, base));
        }
        let refs = refs::store::<H>(ctx)?;
        if let Some(target) = self.target {
            if !target.starts_with(b"refs/") || RefName::new(target).is_err() {
                eprintln!("error: '{}' is not a valid refname", String::from_utf8_lossy(target));
                return Ok(ExitStatus::Failure);
            }
            dest = Some((target.to_vec(), refs.resolve(RefName::new(target)?)?.id.unwrap_or_else(Id::null)));
        }
        let mut history = ranges::history(ctx, &store)?;
        let options = Options {
            order: Order::Topo,
            reverse: self.mode != Mode::Revert,
            full_history: true,
            ..Default::default()
        };
        let mut pending = fori_diff::merge::Plan::<H>::default();
        let mut commits = Vec::new();
        let mut updates = Vec::new();
        let mut mapped = HashMap::new();
        let mut raw = Vec::new();
        let mut scratch = Vec::new();
        let onto = (base, revision::tree(&store, base, &mut scratch)?);
        // A trivial three-way merge can reuse an input tree without reading it.
        if !matches!(store.header(&onto.1), Ok((ObjectKind::Tree, _))) {
            return Err(Error::invalid(format!("Could not read {}", onto.1)));
        }
        let mut last = onto;
        let settings = merge::settings(&ctx.repo.config)?;
        let index = fori_index::Image::empty();
        let disk = match revision::head::<H>(&ctx.repo.layout)?.id {
            Some(head) if ctx.repo.layout.worktree.is_some() => revision::tree(&store, head, &mut scratch)?,
            _ => onto.1,
        };
        let mut integrate = merge::replay_trees(&ctx.repo, &store, &index, disk)?;
        for id in history.excluding(&selection.tips, &selection.exclude, options)? {
            let id = id?;
            store.read(&id, &mut raw)?;
            let commit = Commit::<H>::parse(&raw)?;
            let mut parents = commit.parents();
            let parent = parents.next();
            if parents.next().is_some() {
                if !self.linear {
                    install_picks(&store, &pending, commits)?;
                    return Err(Error::invalid("replaying merge commits is not supported yet!"));
                }
            } else {
                let (parent_id, ours) = if self.linear || self.mode == Mode::Revert {
                    last
                } else {
                    parent.and_then(|p| mapped.get(&p).copied()).unwrap_or(onto)
                };
                let before = match parent {
                    Some(p) => revision::tree(&store, p, &mut scratch)?,
                    None => hash_object(ObjectKind::Tree, b"")?,
                };
                let trees =
                    if self.mode == Mode::Revert { [commit.tree, ours, before] } else { [before, ours, commit.tree] };
                let merged = integrate(trees, &settings, &pending).map_err(|error| {
                    if matches!(error.reason(), fori_core::Reason::Missing(_)) {
                        Error::invalid(format!("collecting merge info failed: {error}"))
                    } else {
                        error
                    }
                })?;
                if !merged.plan.clean() {
                    install_picks(&store, &pending, commits)?;
                    return Ok(ExitStatus::Failure);
                }
                if merged.root == ours && commit.tree != before {
                    last = (parent_id, ours);
                } else {
                    let bytes = self.encode(ctx, id, &commit, parent_id, merged.root)?;
                    let new = hash_object(ObjectKind::Commit, &bytes)?;
                    commits.push((new, bytes));
                    pending.trees.extend(merged.plan.trees);
                    pending.blobs.extend(merged.plan.blobs);
                    last = (new, merged.root);
                }
            }
            mapped.insert(id, last);
            if dest.is_none() {
                for (name, &old) in selection.branches.iter().rev() {
                    if old == id {
                        updates.push(Update { name: name.clone(), old, new: last.0 });
                    }
                }
            }
        }
        drop(integrate);
        if let Some((name, old)) = dest {
            updates.push(Update { name, old, new: last.0 });
        }
        let mut msg = format!("replay {} ", self.mode.flag()).into_bytes();
        if self.mode == Mode::Onto {
            msg.extend_from_slice(base.hex().as_bytes());
        } else {
            msg.extend_from_slice(self.base);
        }
        let mut edits = Vec::new();
        for update in &updates {
            let expected = if update.old == Id::null() { Expected::Missing } else { Expected::Id(update.old) };
            edits.push(Edit {
                name: RefName::new(&update.name)?,
                expected,
                change: Change::Set(update.new),
                follow: Follow::Dereference,
                message: &msg,
            });
        }
        install_picks(&store, &pending, commits)?;
        if self.print {
            for update in updates {
                ctx.out.write_all(b"update ").map_err(output_error)?;
                ctx.out.write_all(&update.name).map_err(output_error)?;
                writeln!(ctx.out, " {} {}", update.new, update.old).map_err(output_error)?;
            }
        } else if !edits.is_empty() {
            refs::publish(ctx, &*refs, &edits, false)?;
        }
        Ok(ExitStatus::Success)
    }
    fn encode<H: HashKind>(
        &self,
        ctx: &Context<'_>,
        id: Id<H>,
        commit: &Commit<'_, H>,
        parent: Id<H>,
        tree: Id<H>,
    ) -> Result<Vec<u8>> {
        if commit.encoding().is_some() {
            return Err(Error::unsupported("encoded replay commit"));
        }
        let author = (self.mode == Mode::Revert).then(|| ctx.repo.config.author()).transpose()?;
        let mut bytes = headers(commit, tree, Some(parent), author.as_deref(), &ctx.repo.config.committer()?)?;
        let message = commit.message();
        if self.mode == Mode::Revert {
            let title = message.trim_ascii_start().split(|&b| b == b'\n').next().unwrap_or_default();
            if let Some(original) = title.strip_prefix(b"Revert \"").filter(|s| !s.starts_with(b"Revert \"")) {
                bytes.extend_from_slice(b"Reapply \"");
                bytes.extend_from_slice(original);
            } else {
                bytes.extend_from_slice(b"Revert \"");
                bytes.extend_from_slice(title);
                bytes.push(b'"');
            }
            bytes.extend_from_slice(b"\n\nThis reverts commit ");
            bytes.extend_from_slice(id.hex().as_bytes());
            bytes.extend_from_slice(b".\n");
        } else {
            bytes.extend_from_slice(message.trim_ascii_start());
        }
        Ok(bytes)
    }
}

/// Retain extra commit headers except signatures, which cover the old bytes.
pub(super) fn headers<H: HashKind>(
    commit: &Commit<'_, H>,
    tree: Id<H>,
    parent: Option<Id<H>>,
    author: Option<&[u8]>,
    committer: &[u8],
) -> Result<Vec<u8>> {
    let mut bytes = format!("tree {tree}\n").into_bytes();
    if let Some(id) = parent {
        bytes.extend_from_slice(b"parent ");
        bytes.extend_from_slice(id.hex().as_bytes());
        bytes.push(b'\n');
    }
    let author = author
        .or_else(|| commit.headers().find_map(|h| h.value(b"author")))
        .ok_or_else(|| Error::corrupt("missing commit author"))?;
    bytes.extend_from_slice(b"author ");
    bytes.extend_from_slice(author);
    bytes.extend_from_slice(b"\ncommitter ");
    bytes.extend_from_slice(committer);
    bytes.push(b'\n');
    for header in commit.headers() {
        if !matches!(
            header.bytes.split(|&b| b == b' ').next(),
            Some(b"tree" | b"parent" | b"author" | b"committer" | b"gpgsig" | b"gpgsig-sha256")
        ) {
            bytes.extend_from_slice(header.bytes);
        }
    }
    bytes.push(b'\n');
    Ok(bytes)
}
