//! Assign a source ref while walking children first, then emit parents first.
//! Only commit IDs, source ordinals and marks live longer than one commit.
use crate::diff_tree::{options::Detection, queue::Queue};
use crate::{Context, ExitStatus, output_error, ranges, revision, show::Trees};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_diff::{quote_path, tree_to_tree};
use fori_history::{Commit, Order, Tag};
use fori_odb::{ObjectStore, Reader};
use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
mod anonymize;
mod cache;
mod filter;
mod marks;
mod signatures;
use anonymize::Anonymous;
use signatures::Mode;
use std::io::{BufWriter, Write};
use std::os::unix::ffi::OsStrExt;

#[derive(Default, PartialEq)]
enum Reencode {
    #[default]
    Abort,
    Keep,
    Utf8,
}

#[derive(Default)]
struct Options<'a> {
    original: bool,
    anonymous: Option<Box<Anonymous>>,
    detection: Detection,
    harder: bool,
    limit: usize,
    depth: usize,
    full: bool,
    done: bool,
    no_data: bool,
    reference: bool,
    mark_tags: bool,
    fake_tagger: bool,
    progress: usize,
    tags: Mode,
    commits: Mode,
    import: Option<(PathBuf, bool)>,
    export: Option<PathBuf>,
    reencode: Reencode,
    paths: Option<std::sync::Arc<fori_repo::Pathspec>>,
    filtered: filter::Tags,
    literal_after: Option<usize>,
    first_parent: bool,
    refspecs: Vec<crate::transfer::refspec::Spec<'a>>,
    deletions: Vec<&'a [u8]>,
    quote: bool,
    args: Vec<&'a [u8]>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts =
        Options { commits: Mode::Strip, quote: ctx.repo.config.boolean("core.quotepath", true)?, ..Default::default() };
    let mut anonymize = false;
    let mut seeds = HashMap::new();
    let mut args_iter = args.iter();
    while let Some(arg) = args_iter.next() {
        match arg.as_bytes() {
            b"--" => {
                // parse-options consumes the first separator. The revision
                // parser can still see traversal flags or its own separator.
                let mut literal = opts.literal_after.is_some();
                let mut paths = Vec::new();
                for arg in args_iter {
                    let path = arg.as_bytes();
                    if !literal && paths.is_empty() {
                        match path {
                            b"--" => {
                                literal = true;
                                continue;
                            }
                            b"--first-parent" => {
                                opts.first_parent = true;
                                continue;
                            }
                            b"--reverse" if opts.first_parent => continue,
                            p if p.starts_with(b"-") => return Err(Error::unsupported("fast-export revision option")),
                            _ => (),
                        }
                    }
                    if !literal
                        && !path.starts_with(b":")
                        && !path.iter().any(|b| b"*?[\\".contains(b))
                        && ctx.cwd.join(OsStr::from_bytes(path)).symlink_metadata().is_err()
                    {
                        if !paths.is_empty() {
                            return Err(Error::unsupported("fast-export path not in worktree"));
                        }
                        opts.args.push(path);
                        continue;
                    }
                    paths.push(arg.clone());
                }
                if !paths.is_empty() {
                    let spec = ctx.repo.config.pathspec(&ctx.repo.layout.prefix, &paths)?;
                    if spec.needs_attributes() {
                        return Err(Error::unsupported("fast-export attribute pathspec"));
                    }
                    opts.paths = Some(std::sync::Arc::new(spec));
                }
                break;
            }
            name if opts.literal_after.is_some() => opts.args.push(name),
            b"--end-of-options" => opts.literal_after = Some(opts.args.len()),
            b"--tag-of-filtered-object=rewrite" => opts.filtered = filter::Tags::Rewrite,
            b"--tag-of-filtered-object=drop" => opts.filtered = filter::Tags::Drop,
            b"--tag-of-filtered-object=abort" => opts.filtered = filter::Tags::Abort,
            b"--first-parent" => opts.first_parent = true,
            flag if flag == b"--refspec" || flag.starts_with(b"--refspec=") => {
                let raw = flag
                    .strip_prefix(b"--refspec=")
                    .or_else(|| args_iter.next().map(|a| a.as_bytes()))
                    .ok_or_else(invalid)?;
                let spec = crate::transfer::refspec::Spec::fetch(raw)?;
                let to = spec.destination.filter(|s| s.starts_with(b"refs/")).ok_or_else(invalid)?;
                if raw.starts_with(b":") {
                    opts.deletions.push(to);
                } else if spec.source.starts_with(b"refs/") {
                    opts.refspecs.push(spec);
                } else {
                    return Err(Error::unsupported("fast-export refspec"));
                }
            }
            b"--show-original-ids" => opts.original = true,
            b"--full-tree" => opts.full = true,
            b"--use-done-feature" => opts.done = true,
            b"--no-data" => opts.no_data = true,
            b"--reference-excluded-parents" => opts.reference = true,
            b"--mark-tags" => opts.mark_tags = true,
            b"--fake-missing-tagger" | b"--no-fake-missing-tagger" => opts.fake_tagger = arg == "--fake-missing-tagger",
            flag if flag == b"--progress" || flag.starts_with(b"--progress=") => {
                let value = flag.strip_prefix(b"--progress=").or_else(|| args_iter.next().map(|a| a.as_bytes()));
                let Some(n) = value.and_then(|v| std::str::from_utf8(v).ok()?.parse::<i32>().ok()) else {
                    return Ok(ExitStatus::Usage);
                };
                opts.progress = n.unsigned_abs() as usize;
            }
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
            b"--reencode=no" => opts.reencode = Reencode::Keep,
            b"--reencode=yes" => opts.reencode = Reencode::Utf8,
            b"--reencode=abort" => opts.reencode = Reencode::Abort,
            flag if flag.starts_with(b"--signed-commits=") => {
                opts.commits = Mode::parse(flag.strip_prefix(b"--signed-commits=").ok_or_else(invalid)?)?
            }
            flag if flag.starts_with(b"--signed-tags=") => {
                opts.tags = Mode::parse(flag.strip_prefix(b"--signed-tags=").ok_or_else(invalid)?)?
            }
            b"--anonymize" => anonymize = true,
            flag if flag == b"--anonymize-map" || flag.starts_with(b"--anonymize-map=") => {
                let Some(map) =
                    flag.strip_prefix(b"--anonymize-map=").or_else(|| args_iter.next().map(|s| s.as_bytes()))
                else {
                    eprintln!("error: option `anonymize-map' requires a value");
                    return Ok(ExitStatus::Usage);
                };
                let mut parts = map.splitn(2, |&b| b == b':');
                let key = parts.next().unwrap_or_default();
                let value = parts.next().unwrap_or(key);
                if key.is_empty() || value.is_empty() {
                    eprintln!("error: --anonymize-map token cannot be empty");
                    return Ok(ExitStatus::Usage);
                }
                if value.contains(&b'\n') || value.contains(&b'\r') {
                    return Err(Error::invalid("invalid anonymization token"));
                }
                seeds.insert(key.to_vec(), value.to_vec());
            }
            b"-M" | b"--find-renames" => opts.detection = Detection::Renames,
            b"-C" | b"--find-copies" => {
                opts.harder |= opts.detection == Detection::Copies;
                opts.detection = Detection::Copies;
            }
            b"--no-renames" => opts.detection = Detection::Off,
            name @ (b"--all" | b"--branches" | b"--tags" | b"--remotes") => opts.args.push(name),
            flag if flag.starts_with(b"-") => return Err(Error::unsupported("fast-export option or pathspec")),
            arg => opts.args.push(arg),
        }
    }
    if anonymize {
        if opts.original || opts.reference || matches!(opts.commits, Mode::Keep | Mode::WarnKeep) {
            return Err(Error::unsupported("anonymized export with original IDs or signatures"));
        }
        let mut state = Box::<Anonymous>::default();
        state.seeds = seeds;
        opts.anonymous = Some(state);
    } else if !seeds.is_empty() {
        return Err(Error::invalid("the option '--anonymize-map' requires '--anonymize'"));
    }
    if opts.detection != Detection::Off {
        opts.limit = usize::try_from(ctx.repo.config.integer("diff.renamelimit", 1000)?).map_err(|_| invalid())?;
        opts.depth = usize::try_from(ctx.repo.config.integer("core.maxtreedepth", 2048)?).map_err(|_| invalid())?;
    }
    if opts.paths.is_some() && opts.import.is_some() {
        opts.full = true;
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
        for (index, &arg) in opts.args.iter().enumerate() {
            let prefix: &[u8] = match arg {
                _ if opts.literal_after.is_some_and(|n| index >= n) => b"",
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
            let rev = revision::resolve::<H>(ctx, name).map_err(|err| {
                if matches!(err.reason(), fori_core::Reason::Invalid(message) if message == "Needed a single revision") {
                    Error::invalid(format!("ambiguous argument '{}': unknown revision or path not in the working tree.\nUse '--' to separate paths from revisions, like this:\n'git <command> [<revision>...] -- [<file>...]'", String::from_utf8_lossy(arg)))
                } else { err }
            })?;
            sources.add(store, rev.name.as_deref().unwrap_or(name), rev.id)?;
        }
        if !opts.refspecs.is_empty() {
            let remap = |name: &mut Vec<u8>| -> Result<()> {
                for spec in &opts.refspecs {
                    if let Some(mapped) = spec.mapped(name)? {
                        *name = mapped;
                        break;
                    }
                }
                Ok(())
            };
            for name in sources.names.iter_mut().chain(sources.tags.iter_mut().map(|(name, _)| name)) {
                remap(name)?;
            }
            for (mut name, id) in std::mem::take(&mut sources.extra) {
                remap(&mut name)?;
                sources.extra.insert(name, id);
            }
        }
        for name in &opts.deletions {
            sources.extra.insert(name.to_vec(), Id::null());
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
    let [overrides, replacements] = ranges::walk_and_body_replacements(ctx)?;
    let retain = overrides.allows_graph() && sources.names.len() == 1;
    let mut history = ranges::history_with(ctx, &store, overrides)?;
    if opts.first_parent && opts.paths.is_some() {
        return Err(Error::unsupported("first-parent path export"));
    }
    let order = fori_history::Options { order: Order::Topo, first_parent: opts.first_parent, ..Default::default() };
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
    let mut bodies = cache::Bodies::default();
    let retain = retain && opts.paths.is_none() && history.graph().is_none();
    let mut walk = history.excluding(&sources.tips, &sources.excluded, order)?;
    if retain {
        bodies.collect(&mut walk, &mut commits)?;
    }
    for id in walk {
        commits.push(id?);
    }
    let mut bypass = filter::Bypass::default();
    if let Some(spec) = opts.paths.clone() {
        crate::rev_list::filter_paths(&mut history, &store, spec);
        bypass.prune(&mut history, &sources, &mut commits)?;
    }
    // Reuse the pinned pack descriptor and decompression buffers across
    // all tree walks, including both sides of each parent comparison.
    let trees = cache::Roots::new(Trees::new(&store), &replacements);
    let mut stream = Stream {
        replacements: &replacements,
        reader: store.reader(),
        out: BufWriter::with_capacity(65536, &mut *ctx.out),
        opts,
        bypass,
        marks,
        table,
        next: initial,
        emitted: 0,
        changes: Queue::default(),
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
    for (position, id) in commits.into_iter().enumerate().rev() {
        let index = if sources.names.len() == 1 { 0 } else { *sources.source.get(&id).ok_or_else(invalid)? };
        let name = sources.names.get(index).ok_or_else(invalid)?;
        sources.extra.remove(name);
        let bytes = if let Some(body) = bodies.at(position) {
            body
        } else {
            stream.reader.read(&replacements.resolve(id)?, &mut raw)?;
            &raw
        };
        let commit = Commit::<H>::parse(bytes)?;
        trees.retain(commit.tree);
        let base = match commit.parents().find_map(|p| stream.bypass.target(p)) {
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
        let mapped = stream.opts.anonymous.as_mut().map(|a| a.path(name, true));
        stream.commit(&store, &trees, id, mapped.as_deref().unwrap_or(name), &commit, base)?;
    }
    for (name, id) in sources.extra.into_iter().rev() {
        let id = stream.bypass.target(id).unwrap_or_else(Id::null);
        stream.send(b"reset ")?;
        let mapped = stream.opts.anonymous.as_mut().map(|a| a.path(&name, true));
        stream.send(mapped.as_deref().unwrap_or(&name))?;
        if let Some(&mark) = stream.marks.get(&id) {
            write!(stream.out, "\nfrom :{mark}\n\n").map_err(output_error)?;
            stream.progress()?;
        } else {
            let target = if stream.opts.reference { id } else { Id::null() };
            write!(stream.out, "\nfrom {target}\n\n").map_err(output_error)?;
        }
    }
    for (name, id) in sources.tags.into_iter().rev() {
        stream.reader.read(&id, &mut raw)?;
        let mapped = stream.opts.anonymous.as_mut().map(|a| a.path(&name, true));
        stream.tag(id, mapped.as_deref().unwrap_or(&name), &raw)?;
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
    replacements: &'a fori_history::Overrides<H>,
    reader: Reader<'a, H>,
    out: BufWriter<&'a mut dyn Write>,
    opts: Options<'a>,
    bypass: filter::Bypass<H>,
    marks: HashMap<Id<H>, u32>,
    table: Option<marks::Table<H>>,
    next: u32,
    emitted: usize,
    changes: Queue<H>,
    quoted: Vec<u8>,
}
impl<H: HashKind> Stream<'_, H> {
    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.out.write_all(bytes).map_err(output_error)
    }
    fn progress(&mut self) -> Result<()> {
        if self.opts.progress != 0 {
            self.emitted += 1;
            if self.emitted.is_multiple_of(self.opts.progress) {
                writeln!(self.out, "progress {} objects", self.emitted).map_err(output_error)?;
            }
        }
        Ok(())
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
        // fast-export checks the payload against the logical ID before assigning a mark.
        if self.opts.anonymous.is_none() && self.replacements.resolve(id)? != id {
            return Err(Error::invalid(format!("oid mismatch in blob {id}")));
        }
        self.send(b"blob\n")?;
        self.mark(id, ObjectKind::Blob)?;
        self.original(id)?;
        if let Some(a) = &mut self.opts.anonymous {
            let body = a.blob();
            writeln!(self.out, "data {}\n{body}", body.len()).map_err(output_error)?;
            return self.progress();
        }
        self.reader.display(&id, &mut self.out, |out, kind, size| {
            if kind != ObjectKind::Blob {
                return Err(invalid());
            }
            writeln!(out, "data {size}").map_err(output_error)
        })?;
        self.send(b"\n")?;
        self.progress()
    }
    fn commit(
        &mut self,
        store: &ObjectStore<H>,
        trees: &cache::Roots<'_, H>,
        id: Id<H>,
        name: &[u8],
        commit: &Commit<'_, H>,
        base: Option<Id<H>>,
    ) -> Result<()> {
        // Only the message is reencoded. Identities and signature headers
        // are byte strings. On conversion failure preserve both label and data.
        let converted = match (commit.encoding(), &self.opts.reencode) {
            (Some(encoding), Reencode::Abort) => {
                return Err(Error::invalid(format!(
                    "encountered commit-specific encoding {} in commit {id}; use --reencode=[yes|no] to handle it",
                    String::from_utf8_lossy(encoding)
                )));
            }
            (Some(encoding), Reencode::Utf8) => encoding_rs::Encoding::for_label(encoding)
                .and_then(|codec| codec.decode_without_bom_handling_and_without_replacement(commit.message())),
            _ => None,
        };
        self.changes.clear();
        let base = if self.opts.full { None } else { base };
        tree_to_tree(trees, base, Some(commit.tree), |change| {
            if let Some(spec) = &self.opts.paths
                && !spec.matches(change.path, None)?
            {
                return Ok(());
            }
            if let Some(item) = change.after
                && item.mode != 0o160000
            {
                self.blob(item.id)?;
            }
            self.changes.add(change, false);
            Ok(())
        })?;
        if self.opts.harder && self.opts.detection == Detection::Copies {
            self.changes.copy_sources(
                trees,
                base,
                |path| self.opts.paths.as_ref().map_or(Ok(true), |spec| spec.matches(path, None)),
                self.opts.depth,
            )?;
        }
        self.changes.detect(store, self.opts.detection, 0, self.opts.limit)?;
        if commit.parents().find_map(|p| self.bypass.target(p)).is_none() {
            self.send(b"reset ")?;
            self.send(name)?;
            self.send(b"\n")?;
        }
        self.send(b"commit ")?;
        self.send(name)?;
        self.send(b"\n")?;
        self.mark(id, ObjectKind::Commit)?;
        self.original(id)?;
        // Git assigns the committer's pseudonym before the author's.
        let committer = self
            .opts
            .anonymous
            .as_mut()
            .and_then(|a| commit.headers().find_map(|h| h.value(b"committer")).map(|v| a.identity(v)));
        for key in [b"author".as_slice(), b"committer", b"encoding"] {
            if key == b"encoding" {
                self.signatures(id, commit)?;
                if converted.is_some() || self.opts.anonymous.is_some() {
                    continue;
                }
            }
            if let Some(value) = commit.headers().find_map(|h| h.value(key)) {
                self.send(key)?;
                self.send(b" ")?;
                if key == b"committer"
                    && let Some(v) = &committer
                {
                    self.send(v)?;
                } else if let Some(a) = &mut self.opts.anonymous {
                    self.out.write_all(&a.identity(value)).map_err(output_error)?;
                } else {
                    self.send(value)?;
                }
                self.send(b"\n")?;
            } else if key != b"encoding" {
                return Err(invalid());
            }
        }
        let message = self.opts.anonymous.as_mut().map(|a| a.message());
        let msg = message.as_deref().or(converted.as_deref()).map_or_else(|| commit.message(), str::as_bytes);
        writeln!(self.out, "data {}", msg.len()).map_err(output_error)?;
        self.send(msg)?;
        let mut prefix = "from";
        for parent in commit.parents() {
            let Some(parent) = self.bypass.target(parent) else { continue };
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
        self.send(b"\n")?;
        self.progress()
    }
    fn files(&mut self) -> Result<()> {
        let paths = &self.changes.paths;
        let source = |p: &crate::diff_tree::queue::Pair<H>| {
            paths.get(p.from.as_ref().unwrap_or(&p.path).clone()).unwrap_or_default()
        };
        // Children before parents; copies before a rename consumes their source.
        self.changes.pairs.sort_by(|x, y| {
            let (a, b) = (source(x), source(y));
            let order = if a.starts_with(b) || b.starts_with(a) { b.len().cmp(&a.len()) } else { a.cmp(b) };
            order.then_with(|| (x.status == b'R').cmp(&(y.status == b'R')))
        });
        let mut changed = std::collections::HashSet::new();
        let mut write_path = |out: &mut BufWriter<&mut dyn Write>, path: &[u8], anon: &mut Option<Box<Anonymous>>| {
            let mapped = anon.as_mut().map(|a| a.path(path, false));
            let path = mapped.as_deref().unwrap_or(path);
            self.quoted.clear();
            quote_path(&mut self.quoted, path, self.opts.quote);
            if path.contains(&b' ') && self.quoted == path {
                out.write_all(b"\"").map_err(output_error)?;
                out.write_all(path).map_err(output_error)?;
                out.write_all(b"\"").map_err(output_error)
            } else {
                out.write_all(&self.quoted).map_err(output_error)
            }
        };
        for pair in &self.changes.pairs {
            let path = paths.get(pair.path.clone()).ok_or_else(invalid)?;
            if self.opts.detection != Detection::Off {
                changed.insert(path);
            }
            let item = pair.new;
            if pair.status == b'D' {
                self.out.write_all(b"D ").map_err(output_error)?;
            } else {
                // A modification already emitted invalidates the old copy source.
                if pair.from.is_some() && !changed.contains(source(pair)) {
                    self.out.write_all(&[pair.status, b' ']).map_err(output_error)?;
                    write_path(&mut self.out, source(pair), &mut self.opts.anonymous)?;
                    self.out.write_all(b" ").map_err(output_error)?;
                    write_path(&mut self.out, path, &mut self.opts.anonymous)?;
                    self.out.write_all(b"\n").map_err(output_error)?;
                    if item == pair.old {
                        continue;
                    }
                }
                write!(self.out, "M {:06o} ", item.mode).map_err(output_error)?;
                if self.opts.no_data || item.mode == 0o160000 {
                    if let Some(a) = &mut self.opts.anonymous {
                        self.out.write_all(a.oid(item.id)).map_err(output_error)?;
                        self.out.write_all(b" ").map_err(output_error)?;
                    } else {
                        write!(self.out, "{} ", item.id).map_err(output_error)?;
                    }
                } else {
                    write!(self.out, ":{} ", self.marks.get(&item.id).ok_or_else(invalid)?).map_err(output_error)?;
                }
            }
            write_path(&mut self.out, path, &mut self.opts.anonymous)?;
            self.out.write_all(b"\n").map_err(output_error)?;
        }
        Ok(())
    }
    fn tag(&mut self, id: Id<H>, name: &[u8], raw: &[u8]) -> Result<()> {
        let tag = Tag::<H>::parse(raw)?;
        let masked = self.opts.anonymous.as_mut().map(|a| a.tag(tag.message()));
        let msg = match &masked {
            Some(m) => m.as_slice(),
            None => self.opts.tags.message(&tag, id, raw)?,
        };
        let mut target = self.marks.get(&tag.target).copied();
        if target.is_none() {
            match self.opts.filtered {
                filter::Tags::Abort => return Err(Error::invalid("tag target not exported")),
                filter::Tags::Drop => return Ok(()),
                filter::Tags::Rewrite if tag.kind == ObjectKind::Tag && !self.opts.mark_tags => {
                    return Err(Error::invalid("cannot export nested tags unless --mark-tags is specified."));
                }
                filter::Tags::Rewrite => {
                    let Some(rewritten) = self.bypass.target(tag.target) else {
                        self.send(b"reset ")?;
                        self.send(name)?;
                        return write!(self.out, "\nfrom {}\n\n", Id::<H>::null()).map_err(output_error);
                    };
                    target = self.marks.get(&rewritten).copied();
                }
            }
        }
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
        if let Some(mark) = target {
            writeln!(self.out, "from :{mark}").map_err(output_error)?;
        } else {
            writeln!(self.out, "from {}", tag.target).map_err(output_error)?;
        }
        self.original(id)?;
        if let Some(tagger) =
            raw.split(|&b| b == b'\n').take_while(|s| !s.is_empty()).find(|s| s.starts_with(b"tagger "))
        {
            if let Some(a) = &mut self.opts.anonymous {
                let ident = a.identity(tagger.strip_prefix(b"tagger ").ok_or_else(invalid)?);
                self.send(b"tagger ")?;
                self.send(&ident)?;
            } else {
                self.send(tagger)?;
            }
            self.send(b"\n")?;
        } else if self.opts.fake_tagger {
            self.send(b"tagger Unspecified Tagger <unspecified-tagger> 0 +0000\n")?;
        }
        writeln!(self.out, "data {}", msg.len()).map_err(output_error)?;
        self.send(msg)?;
        self.send(b"\n")
    }
}
