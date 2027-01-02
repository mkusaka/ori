use crate::{Context, ExitStatus, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_diff::{Item, ReadTrees, TreeIter, quote_path, tree_to_tree_bounded};
use fori_history::{History, Peel, Position, peel};
use fori_repo::Pathspec;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
struct Options {
    depth: usize,
    trees: bool,
    nul: bool,
    limit: Option<usize>,
    specs: Option<fori_repo::Pathspec>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => list::<Sha1>(ctx, args),
        Format::Sha256 => list::<Sha256>(ctx, args),
    }
}

fn list<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut objects = ctx.display_objects::<H>()?;
    objects.reuse_display_bodies();
    let mut history = ranges::history(ctx, &objects)?;
    let mut range = ranges::Range::default();
    let mut opts = Options::default();
    let mut path_args = Vec::new();
    let mut paths = false;
    let mut literal = false;
    let explicit = args.iter().any(|v| v == "--");
    let mut args = args.iter();
    while let Some(word) = args.next() {
        let arg = word.as_bytes();
        if !paths {
            match arg {
                b"--" => {
                    paths = true;
                    continue;
                }
                b"--end-of-options" if !literal => {
                    literal = true;
                    continue;
                }
                _ if literal && arg.starts_with(b"-") => {
                    crate::rev_parse::verify_paths(ctx, std::iter::once(arg))?;
                }
                b"--recursive" => {
                    opts.depth = usize::MAX;
                    continue;
                }
                b"--show-trees" => {
                    opts.trees = true;
                    continue;
                }
                b"--max-depth" | b"-n" | b"--max-count" => {
                    let value = args.next().ok_or_else(|| Error::invalid("missing option value"))?.as_bytes();
                    if arg == b"--max-depth" {
                        opts.depth = depth(value)?;
                    } else {
                        opts.limit = Some(revision::number(value)?);
                    }
                    continue;
                }
                _ => {}
            }
            if let Some(value) = arg.strip_prefix(b"--max-depth=") {
                opts.depth = depth(value)?;
                continue;
            }
            if let Some(value) = arg.strip_prefix(b"--max-count=").or_else(|| arg.strip_prefix(b"-n")) {
                opts.limit = Some(revision::number(value)?);
                continue;
            }
            if let Some(flags) = arg.strip_prefix(b"-") {
                if !flags.is_empty() && flags.iter().all(u8::is_ascii_digit) {
                    opts.limit = Some(revision::number(flags)?);
                    continue;
                }
                for flag in flags {
                    match flag {
                        b'r' => opts.depth = usize::MAX,
                        b't' => opts.trees = true,
                        b'z' => opts.nul = true,
                        _ => {
                            eprintln!("error: unknown last-modified argument: {}", word.to_string_lossy());
                            return crate::help::usage_error(b"last-modified");
                        }
                    }
                }
                continue;
            }
            if !explicit && crate::rev_parse::implicit_path(ctx, arg)? {
                crate::rev_parse::verify_paths(ctx, args.clone().map(|word| word.as_bytes()))?;
                paths = true;
                path_args.push(word.clone());
                continue;
            }
            let invalid = |err| {
                if revision::unresolved_operand(&err) {
                    if explicit || arg.starts_with(b"^") {
                        Error::invalid(format!("bad revision '{}'", word.to_string_lossy()))
                    } else {
                        revision::unknown_argument(arg)
                    }
                } else {
                    err
                }
            };
            if arg.starts_with(b"^")
                || !ranges::object_path(arg)
                    && (arg.windows(2).any(|s| s == b"..") && !arg.starts_with(b"../") && (arg != b".." || explicit)
                        || arg.ends_with(b"^!")
                        || arg.ends_with(b"^@")
                        || ranges::parent_range(arg).is_ok_and(|p| p.is_some()))
            {
                range.add(ctx, &objects, &mut history, arg).map_err(invalid)?;
                continue;
            }
            match revision::resolve::<H>(ctx, arg) {
                Ok(rev) => {
                    let (id, kind) = peel(&objects, rev.id, Peel::Tags, &mut Vec::new())?;
                    if kind != ObjectKind::Commit {
                        eprintln!(
                            "error: revision argument '{}' is a {}, not a commit-ish",
                            word.to_string_lossy(),
                            kind.name()
                        );
                        return Ok(ExitStatus::Negative);
                    }
                    range.tips.push(id);
                    continue;
                }
                Err(e) => return Err(invalid(e)),
            }
        }
        path_args.push(word.clone());
    }
    if !path_args.is_empty() {
        let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, &path_args)?;
        if spec.has_object_mode()
            || spec.needs_attributes() && ctx.repo.layout.worktree.is_none()
            || opts.depth != usize::MAX && spec.has_exclusions()
        {
            return Err(Error::unsupported("last-modified attribute or finite-depth exclude pathspec"));
        }
        if opts.depth != usize::MAX && spec.has_wildcards() {
            return Err(Error::invalid("max-depth cannot be used with wildcard pathspecs"));
        }
        opts.specs = Some(spec);
    }
    let had_tip = !range.tips.is_empty();
    range.tips.retain(|tip| !range.negative.contains(tip));
    let tip = match range.tips.as_slice() {
        [] if had_tip => return Ok(ExitStatus::Success),
        [] => {
            let head = ranges::commit(ctx, &objects, b"HEAD")?;
            if range.negative.contains(&head) {
                return Ok(ExitStatus::Success);
            }
            head
        }
        [tip] => *tip,
        _ => {
            eprintln!("error: last-modified can only operate on one commit at a time");
            return Ok(ExitStatus::Negative);
        }
    };
    let tip = history.position(tip)?;
    let excluded = history.ancestors(&range.negative, None)?;
    let store = Trees(std::cell::RefCell::new(objects.reader()));
    let mut names = Vec::new();
    let initial_tree = history.get(tip)?.tree;
    let snapshot;
    let mut attributes = if opts.specs.as_ref().is_some_and(|spec| spec.needs_attributes()) {
        snapshot = crate::ls_files::snapshot::<H>(&ctx.repo)?;
        Some(fori_work::Cleaner::with_blobs(&ctx.repo, &snapshot.index, |id, buf| objects.read(id, buf).map(drop))?)
    } else {
        None
    };
    opts.collect(&store, initial_tree, &mut Vec::new(), &mut names, 0, &mut |spec, path| {
        let resolved = attributes.as_mut().map(|source| source.checkout_attributes(path)).transpose()?;
        spec.matches(path, resolved.as_ref())
    })?;
    let ids: HashMap<&[u8], usize> = names.iter().enumerate().map(|(i, name)| (name.as_slice(), i)).collect();
    let rank = ranks(&names)?;
    // An unlisted directory only matters as one changed entry.
    let mut parents_of = HashSet::new();
    for name in &names {
        for end in memchr::memchr_iter(b'/', name) {
            parents_of.insert(name.get(..end).ok_or_else(bad)?);
        }
    }
    let mut tree_bytes = Vec::new();
    let mut initial = vec![None; names.len()];
    let mut previous = vec![None; names.len()];
    // An active root entry still has its initial mode and ID. Testing it
    // against the parent doesn't require decoding the child tree again.
    let root_entries = !names.is_empty()
        && parents_of.is_empty()
        && ids.len() == names.len()
        && read_root(&store, initial_tree, &ids, &mut tree_bytes, &mut initial)?;
    let quote = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut line = Vec::new();
    let mut pending = Pending::default();
    let mut parents = Vec::new();
    let mut changed = vec![false; names.len()];
    pending.add(&mut history, tip, (0..names.len()).collect())?;
    while let Some((_, _, _, pos)) = pending.queue.pop() {
        let mut active = pending.paths.remove(&pos).ok_or_else(bad)?;
        let commit = history.get(pos)?;
        let (id, tree) = (commit.id, commit.tree);
        // The starting commit is processed before the negative walk marks its ancestors.
        let boundary = opts.limit == Some(0) || pos != tip && excluded.contains(&pos);
        if !boundary {
            opts.limit = opts.limit.map(|n| n.saturating_sub(1));
            parents.clear();
            parents.extend_from_slice(commit.parents);
            for &parent in &parents {
                let old = history.get(parent)?.tree;
                let direct =
                    old != tree && root_entries && read_root(&store, old, &ids, &mut tree_bytes, &mut previous)?;
                if old != tree && !direct {
                    changed.fill(false);
                    tree_to_tree_bounded(
                        &store,
                        Some(old),
                        Some(tree),
                        2048,
                        |dir| parents_of.contains(dir),
                        |change| {
                            let mut path = change.path;
                            loop {
                                if let Some(&i) = ids.get(path) {
                                    *changed.get_mut(i).ok_or_else(bad)? = true;
                                }
                                let Some(end) = path.iter().rposition(|&b| b == b'/') else { break };
                                path = path.get(..end).ok_or_else(bad)?;
                            }
                            Ok(())
                        },
                    )?;
                }
                // Give a path to the first parent that already had this version.
                let inherited = active
                    .extract_if(.., |i| {
                        old == tree
                            || if direct {
                                initial.get(*i) == previous.get(*i)
                            } else {
                                changed.get(*i) == Some(&false)
                            }
                    })
                    .collect();
                pending.add(&mut history, parent, inherited)?;
                if active.is_empty() {
                    break;
                }
            }
            active.sort_unstable_by_key(|&i| rank.get(i).copied());
        } else {
            active.sort_unstable();
        }
        for index in active {
            let name = names.get(index).ok_or_else(bad)?;
            line.clear();
            if boundary {
                line.push(b'^');
            }
            line.extend_from_slice(id.hex().as_bytes());
            line.push(b'\t');
            if opts.nul {
                line.extend_from_slice(name);
                line.push(0);
            } else {
                quote_path(&mut line, name, quote);
                line.push(b'\n');
            }
            ctx.out.write_all(&line).map_err(output_error)?;
        }
    }
    Ok(ExitStatus::Success)
}

struct Trees<'a, H: HashKind>(std::cell::RefCell<fori_odb::Reader<'a, H>>);

impl<H: HashKind> ReadTrees<H> for Trees<'_, H> {
    fn read_tree(&self, id: Id<H>, out: &mut Vec<u8>) -> Result<()> {
        if self.0.borrow_mut().read_display(&id, out)? != ObjectKind::Tree {
            return Err(Error::corrupt("expected tree"));
        }
        Ok(())
    }
}

fn read_root<H: HashKind>(
    store: &impl ReadTrees<H>,
    tree: Id<H>,
    paths: &HashMap<&[u8], usize>,
    bytes: &mut Vec<u8>,
    entries: &mut [Option<Item<H>>],
) -> Result<bool> {
    entries.fill(None);
    store.read_tree(tree, bytes)?;
    for row in TreeIter::<H>::new(bytes) {
        let row = row?;
        if let Some(&i) = paths.get(row.name)
            && entries.get_mut(i).ok_or_else(bad)?.replace(row.item).is_some()
        {
            // A malformed tree can have a file and directory with the same name.
            return Ok(false);
        }
    }
    Ok(true)
}

fn bad() -> Error {
    Error::corrupt("invalid last-modified path table")
}
fn depth(bytes: &[u8]) -> Result<usize> {
    if let Some(n) = bytes.strip_prefix(b"-") {
        revision::number(n)?;
        Ok(usize::MAX)
    } else {
        revision::number(bytes)
    }
}

#[derive(Default)]
struct Pending {
    queue: BinaryHeap<(u64, u64, Reverse<usize>, Position)>,
    paths: HashMap<Position, Vec<usize>>,
    sequence: usize,
}
impl Pending {
    fn add<H: HashKind>(&mut self, history: &mut History<'_, H>, pos: Position, paths: Vec<usize>) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        if let Some(old) = self.paths.get_mut(&pos) {
            old.extend(paths);
            return Ok(());
        }
        let commit = history.get(pos)?;
        self.queue.push((commit.generation, commit.time, Reverse(self.sequence), pos));
        self.sequence = self.sequence.checked_add(1).ok_or_else(bad)?;
        self.paths.insert(pos, paths);
        Ok(())
    }
}

impl Options {
    fn collect<H: HashKind>(
        &self,
        store: &impl ReadTrees<H>,
        tree: Id<H>,
        path: &mut Vec<u8>,
        names: &mut Vec<Vec<u8>>,
        level: usize,
        matches: &mut impl FnMut(&Pathspec, &[u8]) -> Result<bool>,
    ) -> Result<()> {
        if level >= 128 {
            return Err(Error::unsupported("last-modified deep tree"));
        }
        let mut data = Vec::new();
        store.read_tree(tree, &mut data)?;
        let base = path.len();
        for entry in TreeIter::<H>::new(&data) {
            let entry = entry?;
            path.truncate(base);
            path.extend_from_slice(entry.name);
            let directory = entry.item.mode == 0o040000;
            let selected = match &self.specs {
                None => true,
                Some(spec) if directory => spec.matches_tree_directory(path, true),
                Some(spec) if entry.item.mode == 0o160000 && !spec.needs_attributes() => {
                    spec.matches_directory(path, false)?
                }
                Some(spec) => matches(spec, path)?,
            };
            let recurse = directory
                && selected
                && match &self.specs {
                    None => level < self.depth,
                    Some(_) if self.depth == usize::MAX => true,
                    Some(spec) => spec.descend_at_depth(path, self.depth),
                };
            if selected && (!recurse || self.trees) {
                names.push(path.clone());
            }
            if recurse {
                path.push(b'/');
                self.collect(store, entry.item.id, path, names, level + 1, matches)?;
            }
        }
        Ok(())
    }
}

// Git hashmap.c strhash and resize rules: entries credited to one commit
// appear in bucket order, with each resize reversing the old chains.
fn ranks(names: &[Vec<u8>]) -> Result<Vec<usize>> {
    let mut size = 64usize;
    let mut order = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let hash = name.iter().fold(0x811c9dc5u32, |h, &b| h.wrapping_mul(0x01000193) ^ u32::from(b));
        order.push((hash as usize, i));
        if order.len() > size.saturating_mul(80) / 100 {
            order.reverse();
            size = size.checked_mul(4).ok_or_else(bad)?;
        }
    }
    order.reverse();
    order.sort_by_key(|(hash, _)| hash & (size - 1));
    let mut rank = vec![0; names.len()];
    for (n, (_, i)) in order.into_iter().enumerate() {
        *rank.get_mut(i).ok_or_else(bad)? = n;
    }
    Ok(rank)
}
