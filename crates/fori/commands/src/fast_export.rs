//! Assign a source ref while walking children first, then emit parents first.
//! Only commit IDs, source ordinals and marks live longer than one commit.
use crate::{Context, ExitStatus, output_error, ranges, revision, show::Trees};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_diff::{Item, quote_path, tree_to_tree};
use fori_history::{Commit, Order, Tag};
use fori_odb::{ObjectStore, Reader};
use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
mod marks;
mod signatures;
use signatures::Mode;
use std::io::{BufWriter, Write};
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;

#[derive(Default)]
struct Options<'a> {
    original: bool,
    full: bool,
    done: bool,
    no_data: bool,
    reference: bool,
    mark_tags: bool,
    tags: Mode,
    commits: Mode,
    import: Option<(PathBuf, bool)>,
    export: Option<PathBuf>,
    keep_encoding: bool,
    quote: bool,
    args: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts =
        Options { commits: Mode::Strip, quote: ctx.repo.config.boolean("core.quotepath", true)?, ..Default::default() };
    for arg in args {
        match arg.as_bytes() {
            b"--show-original-ids" => opts.original = true,
            b"--full-tree" => opts.full = true,
            b"--use-done-feature" => opts.done = true,
            b"--no-data" => opts.no_data = true,
            b"--reference-excluded-parents" => opts.reference = true,
            b"--mark-tags" => opts.mark_tags = true,
            flag if flag.starts_with(b"--export-marks=") => {
                let name = flag.strip_prefix(b"--export-marks=").ok_or_else(invalid)?;
                opts.export = Some(ctx.cwd.join(OsStr::from_bytes(name)));
            }
            flag if flag.starts_with(b"--import-marks=") || flag.starts_with(b"--import-marks-if-exists=") => {
                let optional = flag.starts_with(b"--import-marks-if-exists=");
                let name = flag.splitn(2, |&b| b == b'=').nth(1).ok_or_else(invalid)?;
                if opts.import.as_ref().is_some_and(|(_, prior)| *prior != optional) {
                    return Err(Error::invalid(
                        "options '--import-marks' and '--import-marks-if-exists' cannot be used together",
                    ));
                }
                opts.import = Some((ctx.cwd.join(OsStr::from_bytes(name)), optional));
            }
            b"--reencode=no" => opts.keep_encoding = true,
            b"--reencode=abort" => opts.keep_encoding = false,
            flag if flag.starts_with(b"--signed-commits=") => {
                opts.commits = Mode::parse(flag.strip_prefix(b"--signed-commits=").ok_or_else(invalid)?)?
            }
            flag if flag.starts_with(b"--signed-tags=") => {
                opts.tags = Mode::parse(flag.strip_prefix(b"--signed-tags=").ok_or_else(invalid)?)?
            }
            b"--no-renames" => (),
            name @ (b"--all" | b"--branches" | b"--tags" | b"--remotes") => opts.args.push(name),
            flag if flag.starts_with(b"-") => return Err(Error::unsupported("fast-export option or pathspec")),
            arg => opts.args.push(arg),
        }
    }
    // Only the bare invocation is usage. An option-only invocation has
    // an empty revision set and can still emit the done protocol.
    if args.is_empty() {
        eprintln!("usage: git fast-export [<options>] [<revision-range>] [[--] <path>...]");
        return Ok(ExitStatus::Usage);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => export::<Sha1>(ctx, opts),
        Format::Sha256 => export::<Sha256>(ctx, opts),
    }
}

fn invalid() -> Error {
    Error::corrupt("invalid fast-export input")
}

#[derive(Default)]
struct Sources<H: HashKind> {
    names: Vec<Vec<u8>>,
    tips: Vec<Id<H>>,
    source: HashMap<Id<H>, usize>,
    extra: BTreeMap<Vec<u8>, Id<H>>,
    tags: Vec<(Vec<u8>, Id<H>)>,
    blobs: Vec<Id<H>>,
    excluded: Vec<Id<H>>,
}
impl<H: HashKind> Sources<H> {
    fn add(&mut self, store: &ObjectStore<H>, name: &[u8], mut id: Id<H>) -> Result<()> {
        let mut data = Vec::new();
        for depth in 0..128 {
            match store.header(&id)?.0 {
                ObjectKind::Tag => {
                    self.tags.push((name.to_vec(), id));
                    store.read(&id, &mut data)?;
                    id = Tag::<H>::parse(&data)?.target;
                }
                ObjectKind::Commit => {
                    if depth == 0 {
                        self.extra.insert(name.to_vec(), id);
                    }
                    if let std::collections::hash_map::Entry::Vacant(entry) = self.source.entry(id) {
                        entry.insert(self.names.len());
                        self.names.push(name.to_vec());
                        self.tips.push(id);
                    }
                    return Ok(());
                }
                ObjectKind::Blob => {
                    if depth != 0 {
                        self.blobs.push(id);
                    }
                    return Ok(());
                }
                ObjectKind::Tree => {
                    self.tags.truncate(self.tags.len().saturating_sub(depth));
                    return Ok(());
                }
            }
        }
        Err(Error::invalid("tag chain too deep"))
    }
    fn gather(ctx: &Context<'_>, store: &ObjectStore<H>, opts: &Options<'_>) -> Result<Self> {
        let mut sources = Self::default();
        let refs = revision::refs::<H>(&ctx.repo.layout)?;
        for &arg in &opts.args {
            let prefix: &[u8] = match arg {
                b"--all" => b"refs/",
                b"--branches" => b"refs/heads/",
                b"--tags" => b"refs/tags/",
                b"--remotes" => b"refs/remotes/",
                _ => b"",
            };
            if !prefix.is_empty() {
                ranges::ref_pages(&*refs, prefix, |page| {
                    for row in page.rows() {
                        sources.add(store, row.name, row.id)?;
                    }
                    Ok(())
                })?;
                if arg == b"--all" {
                    let head = refs.resolve(fori_refs::RefName::new(b"HEAD")?)?;
                    if head.name == b"HEAD"
                        && let Some(id) = head.id
                    {
                        sources.add(store, b"HEAD", id)?;
                    }
                }
                continue;
            }
            if let Some(excluded) = arg.strip_prefix(b"^") {
                sources.excluded.push(ranges::commit(ctx, store, excluded)?);
                continue;
            }
            let mut name = arg;
            if let Some(n) = arg.windows(2).position(|w| w == b"..") {
                let (left, rest) = arg.split_at(n);
                if rest.starts_with(b"...") {
                    return Err(Error::unsupported("symmetric fast-export range"));
                }
                sources.excluded.push(ranges::commit(ctx, store, left)?);
                name = rest.strip_prefix(b"..").filter(|s| !s.is_empty()).unwrap_or(b"HEAD");
            }
            let rev = revision::resolve::<H>(ctx, name)?;
            sources.add(store, rev.name.as_deref().unwrap_or(name), rev.id)?;
        }
        Ok(sources)
    }
}

fn export<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let mut sources = Sources::gather(ctx, &store, &opts)?;
    let mut marks = HashMap::new();
    let mut table = opts.export.as_ref().map(|_| marks::Table::default());
    let initial = if let Some((path, optional)) = &opts.import {
        let highest = marks::load(&store, path, *optional, &mut marks, table.as_mut())?;
        sources.excluded.extend(marks.keys().copied());
        highest
    } else {
        0
    };
    let mut history = ranges::history(ctx, &store)?;
    let order = fori_history::Options { order: Order::Topo, ..Default::default() };
    let mut commits = Vec::new();
    // Source labels follow discovery, not output order. A newer side tip
    // can discover a shared ancestor before an older merge that precedes
    // it in the topological walk. Reuse the ID buffer for both walks.
    if sources.names.len() > 1 {
        for id in history.excluding(&sources.tips, &sources.excluded, Default::default())? {
            commits.push(id?);
        }
        let mut parents = Vec::new();
        for &id in &commits {
            let index = *sources.source.get(&id).ok_or_else(invalid)?;
            let pos = history.position(id)?;
            parents.clear();
            parents.extend_from_slice(history.get(pos)?.parents);
            for &parent in &parents {
                sources.source.entry(history.id(parent)?).or_insert(index);
            }
        }
    }
    commits.clear();
    for id in history.excluding(&sources.tips, &sources.excluded, order)? {
        commits.push(id?);
    }
    // Reuse the pinned pack descriptor and decompression buffers across
    // all tree walks, including both sides of each parent comparison.
    let trees = Trees::new(&store);
    let mut stream = Stream {
        reader: store.reader(),
        out: BufWriter::with_capacity(65536, &mut *ctx.out),
        opts,
        marks,
        table,
        next: initial,
        paths: Vec::new(),
        changes: Vec::new(),
        quoted: Vec::new(),
    };
    if stream.opts.done {
        stream.send(b"feature done\n")?;
    }
    for id in sources.blobs {
        stream.blob(id)?;
    }
    let mut raw = Vec::new();
    let mut previous = None;
    for id in commits.into_iter().rev() {
        let index = if sources.names.len() == 1 { 0 } else { *sources.source.get(&id).ok_or_else(invalid)? };
        let name = sources.names.get(index).ok_or_else(invalid)?;
        sources.extra.remove(name);
        stream.reader.read(&id, &mut raw)?;
        let commit = Commit::<H>::parse(&raw)?;
        let base = match commit.parents().next() {
            Some(parent) if !stream.opts.full => {
                if let Some((last, tree)) = previous
                    && parent == last
                {
                    Some(tree)
                } else if stream.opts.reference || stream.marks.contains_key(&parent) {
                    let pos = history.position(parent)?;
                    Some(history.get(pos)?.tree)
                } else {
                    None
                }
            }
            _ => None,
        };
        previous = Some((id, commit.tree));
        stream.commit(&trees, id, name, &commit, base)?;
    }
    for (name, id) in sources.extra.into_iter().rev() {
        stream.send(b"reset ")?;
        stream.send(&name)?;
        if let Some(&mark) = stream.marks.get(&id) {
            write!(stream.out, "\nfrom :{mark}\n\n").map_err(output_error)?;
        } else {
            let target = if stream.opts.reference { id } else { Id::null() };
            write!(stream.out, "\nfrom {target}\n\n").map_err(output_error)?;
        }
    }
    for (name, id) in sources.tags.into_iter().rev() {
        stream.reader.read(&id, &mut raw)?;
        stream.tag(id, &name, &raw)?;
    }
    if stream.opts.done {
        stream.send(b"done\n")?;
    }
    stream.out.flush().map_err(output_error)?;
    if initial != stream.next
        && let (Some(path), Some(table)) = (&stream.opts.export, &stream.table)
    {
        table.save(path)?;
    }
    Ok(ExitStatus::Success)
}

struct Stream<'a, H: HashKind> {
    reader: Reader<'a, H>,
    out: BufWriter<&'a mut dyn Write>,
    opts: Options<'a>,
    marks: HashMap<Id<H>, u32>,
    table: Option<marks::Table<H>>,
    next: u32,
    paths: Vec<u8>,
    changes: Vec<(Range<usize>, Option<Item<H>>)>,
    quoted: Vec<u8>,
}
impl<H: HashKind> Stream<'_, H> {
    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.out.write_all(bytes).map_err(output_error)
    }
    fn mark(&mut self, id: Id<H>, kind: ObjectKind) -> Result<()> {
        self.next = self.next.checked_add(1).ok_or_else(|| Error::invalid("too many export marks"))?;
        self.marks.insert(id, self.next);
        if let Some(table) = &mut self.table {
            table.add(id, self.next, kind == ObjectKind::Commit)?;
        }
        writeln!(self.out, "mark :{}", self.next).map_err(output_error)
    }
    fn original(&mut self, id: Id<H>) -> Result<()> {
        if self.opts.original {
            writeln!(self.out, "original-oid {id}").map_err(output_error)?;
        }
        Ok(())
    }
    fn blob(&mut self, id: Id<H>) -> Result<()> {
        if self.opts.no_data || self.marks.contains_key(&id) {
            return Ok(());
        }
        self.send(b"blob\n")?;
        self.mark(id, ObjectKind::Blob)?;
        self.original(id)?;
        self.reader.display(&id, &mut self.out, |out, kind, size| {
            if kind != ObjectKind::Blob {
                return Err(invalid());
            }
            writeln!(out, "data {size}").map_err(output_error)
        })?;
        self.send(b"\n")
    }
    fn commit(
        &mut self,
        trees: &Trees<'_, H>,
        id: Id<H>,
        name: &[u8],
        commit: &Commit<'_, H>,
        base: Option<Id<H>>,
    ) -> Result<()> {
        if commit.encoding().is_some() && !self.opts.keep_encoding {
            return Err(Error::invalid("commit has an explicit encoding; use --reencode=no"));
        }
        self.paths.clear();
        self.changes.clear();
        let base = if self.opts.full { None } else { base };
        tree_to_tree(trees, base, Some(commit.tree), |change| {
            if let Some(item) = change.after
                && item.mode != 0o160000
            {
                self.blob(item.id)?;
            }
            let start = self.paths.len();
            self.paths.extend_from_slice(change.path);
            self.changes.push((start..self.paths.len(), change.after));
            Ok(())
        })?;
        if commit.parents().next().is_none() {
            self.send(b"reset ")?;
            self.send(name)?;
            self.send(b"\n")?;
        }
        self.send(b"commit ")?;
        self.send(name)?;
        self.send(b"\n")?;
        self.mark(id, ObjectKind::Commit)?;
        self.original(id)?;
        for key in [b"author".as_slice(), b"committer", b"encoding"] {
            if key == b"encoding" {
                self.signatures(id, commit)?;
            }
            if let Some(value) = commit.headers().find_map(|h| h.value(key)) {
                self.send(key)?;
                self.send(b" ")?;
                self.send(value)?;
                self.send(b"\n")?;
            } else if key != b"encoding" {
                return Err(invalid());
            }
        }
        let msg = commit.message();
        writeln!(self.out, "data {}", msg.len()).map_err(output_error)?;
        self.send(msg)?;
        let mut prefix = "from";
        for parent in commit.parents() {
            if let Some(mark) = self.marks.get(&parent) {
                writeln!(self.out, "{prefix} :{mark}").map_err(output_error)?;
            } else if self.opts.reference {
                writeln!(self.out, "{prefix} {parent}").map_err(output_error)?;
            } else {
                continue;
            }
            prefix = "merge";
        }
        if self.opts.full {
            self.send(b"deleteall\n")?;
        }
        self.files()?;
        self.send(b"\n")
    }
    fn files(&mut self) -> Result<()> {
        let paths = &self.paths;
        // A directory's old contents must disappear before a file replaces it.
        self.changes.sort_by(|(a, _), (b, _)| {
            let a = paths.get(a.clone()).unwrap_or_default();
            let b = paths.get(b.clone()).unwrap_or_default();
            if a.starts_with(b) || b.starts_with(a) { b.len().cmp(&a.len()) } else { a.cmp(b) }
        });
        for (range, item) in &self.changes {
            if let Some(item) = item {
                write!(self.out, "M {:06o} ", item.mode).map_err(output_error)?;
                if self.opts.no_data || item.mode == 0o160000 {
                    write!(self.out, "{} ", item.id).map_err(output_error)?;
                } else {
                    write!(self.out, ":{} ", self.marks.get(&item.id).ok_or_else(invalid)?).map_err(output_error)?;
                }
            } else {
                self.out.write_all(b"D ").map_err(output_error)?;
            }
            let path = paths.get(range.clone()).ok_or_else(invalid)?;
            self.quoted.clear();
            quote_path(&mut self.quoted, path, self.opts.quote);
            if path.contains(&b' ') && self.quoted == path {
                self.out.write_all(b"\"").map_err(output_error)?;
                self.out.write_all(path).map_err(output_error)?;
                self.out.write_all(b"\"\n").map_err(output_error)?;
            } else {
                self.quoted.push(b'\n');
                self.out.write_all(&self.quoted).map_err(output_error)?;
            }
        }
        Ok(())
    }
    fn tag(&mut self, id: Id<H>, name: &[u8], raw: &[u8]) -> Result<()> {
        let tag = Tag::<H>::parse(raw)?;
        let msg = self.opts.tags.message(&tag, id, raw)?;
        let target = self.marks.get(&tag.target).copied().ok_or_else(|| Error::invalid("tag target not exported"))?;
        if tag.kind == ObjectKind::Tag {
            self.send(b"reset ")?;
            self.send(name)?;
            write!(self.out, "\nfrom {}\n\n", Id::<H>::null()).map_err(output_error)?;
        }
        self.send(b"tag ")?;
        self.send(name.strip_prefix(b"refs/tags/").unwrap_or(name))?;
        self.send(b"\n")?;
        if self.opts.mark_tags {
            self.mark(id, ObjectKind::Tag)?;
        }
        writeln!(self.out, "from :{target}").map_err(output_error)?;
        self.original(id)?;
        if let Some(tagger) =
            raw.split(|&b| b == b'\n').take_while(|s| !s.is_empty()).find(|s| s.starts_with(b"tagger "))
        {
            self.send(tagger)?;
            self.send(b"\n")?;
        }
        writeln!(self.out, "data {}", msg.len()).map_err(output_error)?;
        self.send(msg)?;
        self.send(b"\n")
    }
}
