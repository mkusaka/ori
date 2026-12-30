mod commit;
mod input;
mod marks;
mod options;
mod tree;
mod usage;

use crate::{Context, ExitStatus, effects::refs, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::Commit;
use fori_odb::{ObjectStore, OpenPack};
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use input::Input;
use marks::Marks;
use options::Options;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use tree::Tree;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if let Some(status) = usage::early(ctx, args)? {
        return Ok(status);
    }
    let input = Input::new(io::stdin().lock());
    match ctx.repo.layout.format {
        Format::Sha1 => import::<Sha1>(ctx, args, input),
        Format::Sha256 => import::<Sha256>(ctx, args, input),
    }
}

struct Objects<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    replacements: fori_history::Overrides<H>,
    pack: OpenPack<'a, H>,
    stats: Statistics<H>,
    // Tree children finish before their parents, and the commit comes last.
    // All three can reuse the same serialization buffer.
    encoded: Vec<u8>,
}
impl<H: HashKind> Objects<'_, H> {
    fn header(&mut self, id: &Id<H>) -> Result<(ObjectKind, u64)> {
        if self.pack.contains(id)? { self.pack.header(id) } else { self.store.header(&self.replacements.resolve(*id)?) }
    }
    fn read(&mut self, id: &Id<H>, data: &mut Vec<u8>) -> Result<ObjectKind> {
        if self.pack.contains(id)? {
            self.pack.read(id, data)
        } else {
            self.store.read(&self.replacements.resolve(*id)?, data)
        }
    }
    fn tree(&mut self, id: Id<H>) -> Result<Id<H>> {
        let mut data = Vec::new();
        match self.header(&id)?.0 {
            ObjectKind::Tree => Ok(id),
            ObjectKind::Commit => {
                self.read(&id, &mut data)?;
                Ok(Commit::<H>::parse(&data)?.tree)
            }
            _ => Err(Error::invalid("expected a commit or tree")),
        }
    }
}

#[derive(Clone, Copy)]
struct Tip<H: HashKind> {
    id: Id<H>,
    tree: Id<H>,
}

struct Branch<H: HashKind> {
    tip: Option<Tip<H>>,
    order: (u32, std::cmp::Reverse<usize>),
}

struct Import<'a, H: HashKind> {
    opts: Options,
    edges: Option<std::fs::File>,
    objects: Objects<'a, H>,
    branches: BTreeMap<Vec<u8>, Branch<H>>,
    serial: usize,
    // The next commit normally edits the same tree. Retain just one open
    // root so that it need not flush and inflate the pack on every edit.
    hot: Option<(Tip<H>, Tree<H>)>,
    notes: Option<(Id<H>, tree::Notes)>,
    tags: Vec<(Vec<u8>, Id<H>)>,
    marks: Marks<H>,
    submodules: BTreeMap<Vec<u8>, Id<H>>,
    message: Vec<u8>,
    reply: Box<dyn Write>,
    failed: bool,
}

struct Statistics<H: HashKind> {
    attempts: u64,
    total: u64,
    packs: u64,
    loose_limit: usize,
    loose: std::collections::BTreeSet<Id<H>>,
}

impl<H: HashKind> Statistics<H> {
    fn record(&mut self, id: Id<H>) {
        self.attempts += 1;
        // Once the import exceeds the loose limit, the installed pack supplies its count.
        if self.loose.len() <= self.loose_limit {
            self.loose.insert(id);
        }
    }
}

#[test]
fn count_duplicate_loose_objects() {
    let mut stats = Statistics::<Sha1> { attempts: 0, total: 0, packs: 0, loose_limit: 1, loose: Default::default() };
    stats.record(Id::null());
    stats.record(Id::null());
    assert_eq!((stats.attempts, stats.loose.len()), (2, 1));
}

fn import<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString], mut input: Input<impl BufRead>) -> Result<ExitStatus> {
    // Ref publication checks HEAD even for unrelated branches. A clone may
    // still have a placeholder symref that the backend cannot follow.
    let refs = refs::store::<H>(ctx)?;
    if let Err(error) = refs.resolve(RefName::new(b"HEAD")?) {
        if matches!(error.reason(), fori_core::Reason::Corrupt(_)) {
            return Err(Error::unsupported("fast-import with unresolved HEAD"));
        }
        return Err(error);
    }
    let opts = Options::parse(ctx, args, &mut input)?;
    let store = ctx.objects::<H>()?;
    let replacements = ranges::display_replacements(ctx, &*refs)?;
    refs::log_policy(ctx)?;
    let mut marks = Marks::new(&ctx.repo.layout.git_dir);
    for (path, optional) in &opts.import {
        marks.load(&store, path, *optional)?;
    }
    let reply: Box<dyn Write> = match opts.fd {
        1 => Box::new(io::stdout()),
        2 => Box::new(io::stderr()),
        fd => {
            let path = format!("/dev/fd/{fd}");
            Box::new(
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&path)
                    .map_err(|e| Error::io("open cat-blob descriptor", path, e))?,
            )
        }
    };
    let submodules = Marks::submodules(&opts)?;
    let mut pack = store.open_pack(&opts.pack, opts.threshold)?;
    pack.reuse_import_sources(None);
    let stats = Statistics {
        attempts: 0,
        total: 0,
        packs: 0,
        loose_limit: if opts.stats { opts.unpack_limit as usize } else { 0 },
        loose: Default::default(),
    };
    let edges = opts
        .edges
        .as_ref()
        .map(|path| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|e| Error::io("open pack edges", path, e))
        })
        .transpose()?;
    let mut state = Import {
        opts,
        edges,
        objects: Objects { store: &store, replacements, pack, stats, encoded: Vec::new() },
        message: Vec::new(),
        branches: BTreeMap::new(),
        serial: 0,
        hot: None,
        notes: None,
        tags: Vec::new(),
        submodules,
        marks,
        reply,
        failed: false,
    };
    let status = loop {
        let line = match input.next()? {
            None if state.opts.done => return Err(Error::invalid("stream ends early: expected done")),
            None => b"done".as_slice(),
            Some(line) => line,
        };
        match line {
            b"done" | b"checkpoint" => {
                let done = line == b"done";
                if let Some(status) = state.checkpoint(ctx)? {
                    break status;
                }
                if done {
                    break if state.failed { ExitStatus::Failure } else { ExitStatus::Success };
                }
                input.optional_lf()?;
            }
            b"alias" => {
                input.optional_lf()?;
                let mark = optional_mark(&mut input)?.ok_or_else(|| Error::invalid("alias requires a mark"))?;
                let token =
                    input.required()?.strip_prefix(b"to ").ok_or_else(|| Error::invalid("alias requires a target"))?;
                let tip = state.tip(ctx, token)?;
                state.marks.define(&mark, tip.id)?;
                if input.next()?.is_some_and(|line| !line.is_empty()) {
                    input.unread();
                }
            }
            b"blob" => {
                let mark = optional_mark(&mut input)?;
                let id = state.blob(&mut input)?;
                if let Some(mark) = mark {
                    state.marks.define(&mark, id)?;
                }
            }
            _ if line.starts_with(b"commit ") => {
                let name = branch_name(line.strip_prefix(b"commit ").unwrap_or_default())?;
                state.commit(ctx, &mut input, name)?;
            }
            _ if line.starts_with(b"tag ") => {
                let name = line.strip_prefix(b"tag ").unwrap_or_default().to_vec();
                state.tag(ctx, &mut input, &name)?;
            }
            _ if line.starts_with(b"reset ") => {
                let name = branch_name(line.strip_prefix(b"reset ").unwrap_or_default())?;
                let mut tip = None;
                let mut delete = false;
                if let Some(next) = input.next()? {
                    if let Some(from) = next.strip_prefix(b"from ") {
                        delete = Id::<H>::from_hex(from).is_some_and(|id| id.is_null());
                        if !delete {
                            tip = Some(state.tip(ctx, from)?);
                        }
                        if input.next()?.is_some_and(|line| !line.is_empty()) {
                            input.unread();
                        }
                    } else if !next.is_empty() {
                        input.unread();
                    }
                }
                if delete {
                    state.tags.retain(|(tag, _)| *tag != name);
                }
                if tip.is_some() || delete {
                    state.update(name, tip);
                } else {
                    state.branches.remove(&name);
                }
            }
            _ if line.starts_with(b"progress ") => {
                ctx.line(line)?;
                ctx.out.flush().map_err(output_error)?;
                input.optional_lf()?;
            }
            _ if state.query(ctx, line, None)? => (),
            _ => return Err(Error::invalid(format!("unsupported command: {}", String::from_utf8_lossy(line)))),
        }
    };
    // Even a failed marks export leaves a fresh, empty pack. Discard it
    // explicitly rather than letting its buffered header flush on drop.
    state.objects.pack.finish_import(&state.opts.install, 0)?;
    if let (Some(file), Some(path)) = (state.edges, &state.opts.edges) {
        fori_core::close(file).map_err(|e| Error::io("close pack edges", path, e))?;
    }
    if state.opts.stats {
        let stats = &state.objects.stats;
        eprintln!(
            "fast-import statistics:\nTotal objects:   {:10} ({:10} duplicates)\nPackfiles:       {:10}",
            stats.total,
            stats.attempts.saturating_sub(stats.total),
            stats.packs
        );
    }
    Ok(status)
}

fn branch_name(name: &[u8]) -> Result<Vec<u8>> {
    let reference = RefName::new(name)?;
    if !name.starts_with(b"refs/") && !reference.is_root() && !reference.is_branch_slot() {
        return Err(Error::invalid("expected a full reference name"));
    }
    Ok(name.to_vec())
}

fn optional_mark(input: &mut Input<impl BufRead>) -> Result<Option<Vec<u8>>> {
    let line = input.required()?;
    let mark = line.strip_prefix(b"mark ").map(<[u8]>::to_vec);
    if mark.is_none() {
        input.unread();
    }
    if !input.required()?.starts_with(b"original-oid ") {
        input.unread();
    }
    Ok(mark)
}

impl<H: HashKind> Import<'_, H> {
    fn update(&mut self, name: Vec<u8>, tip: Option<Tip<H>>) {
        if let Some(branch) = self.branches.get_mut(&name) {
            branch.tip = tip;
            return;
        }
        // Git builtin/fast-import.c:hc_str and dump_branches. Ref publication
        // order is observable in reftable indices, including bucket collisions.
        let hash = name.iter().fold(0u32, |h, &c| h.wrapping_mul(31).wrapping_add_signed(i32::from(c as i8)));
        let order = (hash % 1039, std::cmp::Reverse(self.serial));
        self.serial = self.serial.saturating_add(1);
        self.branches.insert(name, Branch { tip, order });
    }
    fn blob(&mut self, input: &mut Input<impl BufRead>) -> Result<Id<H>> {
        let id = input.data(|size, body| self.objects.pack.append_reader(ObjectKind::Blob, size, body))?;
        self.objects.stats.record(id);
        Ok(id)
    }
    fn resolve(&self, ctx: &Context<'_>, token: &[u8]) -> Result<Id<H>> {
        if token.starts_with(b":") {
            return self.marks.get(token);
        }
        if let Some(id) = Id::from_hex(token) {
            return Ok(id);
        }
        if let Some(tip) = self.branches.get(token).and_then(|branch| branch.tip) {
            return Ok(tip.id);
        }
        Ok(revision::resolve::<H>(ctx, token)?.id)
    }
    fn tip(&mut self, ctx: &Context<'_>, token: &[u8]) -> Result<Tip<H>> {
        if let Some(tip) = self.branches.get(token).and_then(|branch| branch.tip) {
            return Ok(tip);
        }
        let mut id = self.resolve(ctx, token)?;
        if let Some((tip, _)) = &self.hot
            && tip.id == id
        {
            return Ok(*tip);
        }
        let mut data = Vec::new();
        for _ in 0..128 {
            let (kind, size) = self.objects.header(&id)?;
            if token.starts_with(b":") && kind != ObjectKind::Commit {
                return Err(Error::invalid(format!("mark {} not a commit", String::from_utf8_lossy(token))));
            }
            if !matches!(kind, ObjectKind::Commit | ObjectKind::Tag) || size > 128 << 20 {
                return Err(Error::invalid("expected commit or tag"));
            }
            self.objects.read(&id, &mut data)?;
            if kind == ObjectKind::Commit {
                return Ok(Tip { id, tree: Commit::<H>::parse(&data)?.tree });
            }
            id = fori_history::Tag::<H>::parse(&data)?.target;
        }
        Err(Error::invalid("tag chain too deep"))
    }
    // A terminal status stops the stream without another checkpoint at EOF.
    fn checkpoint(&mut self, ctx: &Context<'_>) -> Result<Option<ExitStatus>> {
        let mut next = self.objects.store.open_pack(&self.opts.pack, self.opts.threshold)?;
        next.reuse_import_sources(Some(&mut self.objects.pack));
        next.check_import_sources()?;
        let pack = std::mem::replace(&mut self.objects.pack, next);
        let mut branches: Vec<_> = self.branches.iter().collect();
        branches.sort_unstable_by_key(|(_, branch)| branch.order);
        let mut boundary = String::new();
        if self.edges.is_some() {
            let tips = branches.iter().filter_map(|(_, b)| b.tip.map(|t| t.id));
            for id in tips.chain(self.tags.iter().map(|(_, id)| *id)) {
                if pack.contains(&id)? {
                    boundary.push(' ');
                    boundary.push_str(&id.to_string());
                }
            }
        }
        let installed = pack.finish_import(&self.opts.install, self.opts.unpack_limit)?;
        let stats = &mut self.objects.stats;
        if let Some(pack) = &installed {
            stats.total += u64::from(pack.count);
            stats.packs += 1;
            if let Some(file) = &mut self.edges {
                use std::os::unix::ffi::OsStrExt;
                let root = &ctx.repo.layout.objects_dir;
                let path =
                    root.strip_prefix(&ctx.cwd).unwrap_or(root).join(format!("pack/pack-{}.pack", pack.checksum));
                let line = [path.as_os_str().as_bytes(), b":", boundary.as_bytes(), b"\n"].concat();
                file.write_all(&line).map_err(|e| Error::io("write pack edges", &path, e))?;
            }
        } else {
            stats.total += stats.loose.len() as u64;
        }
        stats.loose.clear();
        let refs = refs::store::<H>(ctx)?;
        let mut history = ranges::history(ctx, self.objects.store)?;
        let mut ref_error = false;
        for (name, branch) in branches {
            let tip = branch.tip.filter(|tip| {
                let keep = name.strip_prefix(b"refs/replace/") != Some(tip.id.hex().as_bytes());
                if !keep && !self.opts.quiet {
                    eprintln!("warning: dropping {} since it would point to itself", String::from_utf8_lossy(name));
                }
                keep
            });
            let name = RefName::new(name)?;
            let old = refs.resolve(name)?.id;
            let expected = old.map_or(Expected::Missing, Expected::Id);
            if let (Some(old), Some(new)) = (old, tip)
                && !self.opts.force
                && !history.is_ancestor(
                    fori_history::peel(
                        self.objects.store,
                        old,
                        fori_history::Peel::To(ObjectKind::Commit),
                        &mut Vec::new(),
                    )?
                    .0,
                    new.id,
                )?
            {
                eprintln!(
                    "warning: not updating {} (new tip {} does not contain {})",
                    String::from_utf8_lossy(name.as_bytes()),
                    new.id,
                    old
                );
                self.failed = true;
                continue;
            }
            if old.is_none() && tip.is_none() {
                continue;
            }
            let change = tip.map_or(Change::Delete, |tip| Change::Set(tip.id));
            let edit = Edit { name, expected, change, follow: Follow::Dereference, message: b"fast-import" };
            self.objects.pack.check_import_sources()?;
            if let Err(e) = refs::publish_named(ctx, &*refs, edit, false) {
                eprintln!("error: {e}");
                ref_error = true;
            }
        }
        if !self.tags.is_empty() {
            let mut edits = Vec::with_capacity(self.tags.len());
            for (name, id) in &self.tags {
                let name = RefName::new(name)?;
                let expected = refs.resolve(name)?.id.map_or(Expected::Missing, Expected::Id);
                edits.push(Edit {
                    name,
                    expected,
                    change: Change::Set(*id),
                    follow: Follow::Dereference,
                    message: b"fast-import",
                });
            }
            self.objects.pack.check_import_sources()?;
            if let Err(e) = refs::publish(ctx, &*refs, &edits, false) {
                eprintln!("error: {e}");
                ref_error = true;
            }
        }
        self.failed |= ref_error;
        self.objects.pack.check_import_sources()?;
        if let Some(path) = &self.opts.export
            && let Err(e) = self.marks.save(path)
        {
            // Keep this checkpoint's transaction failure and both diagnostics.
            // A peer dispute or a failed generation check is still fatal.
            if ref_error && matches!(e.reason(), fori_core::Reason::Io { action: "write marks", .. }) {
                eprintln!("error: {e}");
                return Ok(Some(ExitStatus::Failure));
            }
            eprintln!("fatal: {e}");
            return Ok(Some(ExitStatus::Fatal));
        }
        Ok(None)
    }
    fn query(&mut self, ctx: &Context<'_>, line: &[u8], current: Option<&mut Tree<H>>) -> Result<bool> {
        if let Some(mark) = line.strip_prefix(b"get-mark ") {
            writeln!(self.reply, "{}", self.marks.get(mark)?).map_err(output_error)?;
        } else if let Some(token) = line.strip_prefix(b"cat-blob ") {
            let id = self.resolve(ctx, token)?;
            let (kind, size) = match self.objects.header(&id) {
                Err(error) if matches!(error.reason(), fori_core::Reason::Missing(_)) => {
                    writeln!(self.reply, "{id} missing").map_err(output_error)?;
                    self.reply.flush().map_err(output_error)?;
                    return Ok(true);
                }
                result => result?,
            };
            if kind != ObjectKind::Blob {
                return Err(Error::invalid("expected blob"));
            }
            writeln!(self.reply, "{id} blob {size}").map_err(output_error)?;
            if self.objects.pack.contains(&id)? {
                self.objects.pack.copy_blob(&id, &mut self.reply)?;
            } else {
                self.objects.store.stream(&self.objects.replacements.resolve(id)?, &mut self.reply)?;
            }
            self.reply.write_all(b"\n").map_err(output_error)?;
        } else if let Some(args) = line.strip_prefix(b"ls ") {
            let mut other;
            let (tree, path) = if args.starts_with(b"\"") {
                (current.ok_or_else(|| Error::invalid("ls requires a tree"))?, args)
            } else {
                let mut words = args.splitn(2, |&b| b == b' ');
                let token = words.next().unwrap_or_default();
                if token.len() > 2 * H::LEN && token.get(..2 * H::LEN).and_then(Id::<H>::from_hex).is_some() {
                    return Err(Error::invalid("missing space after tree-ish"));
                }
                let id = self.resolve(ctx, token)?;
                other = Tree::Stored(self.objects.tree(id)?);
                (&mut other, words.next().ok_or_else(|| Error::invalid("ls requires a path"))?)
            };
            let mut decoded = Vec::new();
            let path = commit::path(path, &mut decoded)?;
            if let Some(item) = tree.lookup(&mut self.objects, path)? {
                let kind = match item.mode {
                    0o040000 => "tree",
                    0o160000 => "commit",
                    _ => "blob",
                };
                write!(self.reply, "{:06o} {kind} {}\t", item.mode, item.id).map_err(output_error)?;
            } else {
                self.reply.write_all(b"missing ").map_err(output_error)?;
            }
            let mut quoted = Vec::new();
            fori_diff::quote_path(&mut quoted, path, true);
            quoted.push(b'\n');
            self.reply.write_all(&quoted).map_err(output_error)?;
        } else {
            return Ok(false);
        }
        self.reply.flush().map_err(output_error)?;
        Ok(true)
    }
}
