use crate::{Context, ExitStatus, output_error, ranges, revision, stage::Store};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_diff::{ReadTrees, TreeIter, quote_path, tree_to_tree_bounded};
use fori_history::{History, Peel, Position, peel};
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
    let objects = ctx.display_objects::<H>()?;
    let mut history = ranges::history(ctx, &objects)?;
    let mut range = ranges::Range::default();
    let mut opts = Options::default();
    let mut path_args = Vec::new();
    let mut paths = false;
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
            if arg.starts_with(b"^")
                || arg.windows(2).any(|s| s == b"..") && !arg.starts_with(b"../") && arg != b".."
                || revision::split_path(arg).1.is_none()
                    && (arg.ends_with(b"^!")
                        || arg.ends_with(b"^@")
                        || ranges::parent_range(arg).is_ok_and(|p| p.is_some()))
                    && (explicit || !ctx.cwd.join(word).exists())
            {
                range.add(ctx, &objects, &mut history, arg)?;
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
                Err(e) if explicit || !ctx.cwd.join(word).exists() => return Err(e),
                Err(_) => paths = true,
            }
        }
        path_args.push(word.clone());
    }
    if !path_args.is_empty() {
        let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, &path_args)?;
        if spec.needs_attributes() || spec.exclusions().contains(&true) {
            return Err(Error::unsupported("last-modified attribute or exclude pathspec"));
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
        [] => ranges::commit(ctx, &objects, b"HEAD")?,
        [tip] => *tip,
        _ => {
            eprintln!("error: last-modified can only operate on one commit at a time");
            return Ok(ExitStatus::Negative);
        }
    };
    let tip = history.position(tip)?;
    let excluded = history.ancestors(&range.negative, None)?;
    let store = Store(&objects);
    let mut names = Vec::new();
    opts.collect(&store, history.get(tip)?.tree, &mut Vec::new(), &mut names, 0)?;
    let ids: HashMap<&[u8], usize> = names.iter().enumerate().map(|(i, name)| (name.as_slice(), i)).collect();
    let rank = ranks(&names)?;
    // An unlisted directory only matters as one changed entry.
    let mut parents_of = HashSet::new();
    for name in &names {
        for end in memchr::memchr_iter(b'/', name) {
            parents_of.insert(name.get(..end).ok_or_else(bad)?);
        }
    }
    let quote = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut line = Vec::new();
    let mut pending = Pending::default();
    let mut parents = Vec::new();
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
                let mut changed = HashSet::new();
                let (old, listed) = (history.get(parent)?.tree, |dir: &[u8]| parents_of.contains(dir));
                tree_to_tree_bounded(&store, Some(old), Some(tree), 2048, listed, |change| {
                    let mut path = change.path;
                    loop {
                        if let Some(&i) = ids.get(path) {
                            changed.insert(i);
                        }
                        let Some(end) = path.iter().rposition(|&b| b == b'/') else { break };
                        path = path.get(..end).ok_or_else(bad)?;
                    }
                    Ok(())
                })?;
                // Give a path to the first parent that already had this version.
                let inherited = active.extract_if(.., |i| !changed.contains(i)).collect();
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
        store: &Store<'_, H>,
        tree: Id<H>,
        path: &mut Vec<u8>,
        names: &mut Vec<Vec<u8>>,
        level: usize,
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
                Some(spec) if directory => {
                    spec.matches_directory(path, true)? || spec.has_wildcards() && spec.may_match_directory(path, false)
                }
                Some(spec) => spec.matches(path, None)?,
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
                self.collect(store, entry.item.id, path, names, level + 1)?;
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
