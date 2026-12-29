mod commit;
mod input;
mod marks;
mod options;
mod tree;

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
    let mut input = Input::new(io::stdin().lock());
    let opts = Options::parse(ctx, args, &mut input)?;
    match ctx.repo.layout.format {
        Format::Sha1 => import::<Sha1>(ctx, opts, input),
        Format::Sha256 => import::<Sha256>(ctx, opts, input),
    }
}

struct Objects<'a, H: HashKind> {
    store: &'a ObjectStore<H>,
    pack: OpenPack<'a, H>,
}
impl<H: HashKind> Objects<'_, H> {
    fn header(&mut self, id: &Id<H>) -> Result<(ObjectKind, u64)> {
        if self.pack.contains(id) { self.pack.header(id) } else { self.store.header(id) }
    }
    fn read(&mut self, id: &Id<H>, data: &mut Vec<u8>) -> Result<ObjectKind> {
        if self.pack.contains(id) { self.pack.read(id, data) } else { self.store.read(id, data) }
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

struct Import<'a, H: HashKind> {
    opts: Options,
    objects: Objects<'a, H>,
    branches: BTreeMap<Vec<u8>, Option<Tip<H>>>,
    tags: Vec<(Vec<u8>, Id<H>)>,
    marks: Marks<H>,
    reply: Box<dyn Write>,
    failed: bool,
}

fn import<H: HashKind>(ctx: &mut Context<'_>, opts: Options, mut input: Input<impl BufRead>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    refs::log_policy(ctx)?;
    refs::store::<H>(ctx)?;
    let mut marks = Marks::default();
    if let Some((path, optional)) = &opts.import {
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
    let pack = store.open_pack(&opts.pack, opts.threshold)?;
    let mut state = Import {
        opts,
        objects: Objects { store: &store, pack },
        branches: BTreeMap::new(),
        tags: Vec::new(),
        marks,
        reply,
        failed: false,
    };
    loop {
        let Some(line) = input.next()? else {
            if state.opts.done {
                return Err(Error::invalid("stream ends early: expected done"));
            }
            break;
        };
        match line {
            b"" => (),
            b"done" => break,
            b"checkpoint" => state.checkpoint(ctx)?,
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
                    } else {
                        input.unread();
                    }
                }
                if delete {
                    state.tags.retain(|(tag, _)| *tag != name);
                }
                if tip.is_some() || delete {
                    state.branches.insert(name, tip);
                } else {
                    state.branches.remove(&name);
                }
            }
            _ if line.starts_with(b"progress ") => {
                ctx.line(line)?;
                ctx.out.flush().map_err(output_error)?;
            }
            _ if state.query(ctx, line, None)? => (),
            _ => return Err(Error::invalid(format!("unsupported command: {}", String::from_utf8_lossy(line)))),
        }
    }
    state.checkpoint(ctx)?;
    Ok(if state.failed { ExitStatus::Failure } else { ExitStatus::Success })
}

fn branch_name(name: &[u8]) -> Result<Vec<u8>> {
    if !name.starts_with(b"refs/") {
        return Err(Error::invalid("expected a full reference name"));
    }
    RefName::new(name)?;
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
    fn blob(&mut self, input: &mut Input<impl BufRead>) -> Result<Id<H>> {
        input.data(|size, body| self.objects.pack.append_reader(ObjectKind::Blob, size, body))
    }
    fn resolve(&self, ctx: &Context<'_>, token: &[u8]) -> Result<Id<H>> {
        if token.starts_with(b":") {
            return self.marks.get(token);
        }
        if let Some(id) = Id::from_hex(token) {
            return Ok(id);
        }
        if let Some(Some(tip)) = self.branches.get(token) {
            return Ok(tip.id);
        }
        Ok(revision::resolve::<H>(ctx, token)?.id)
    }
    fn tip(&mut self, ctx: &Context<'_>, token: &[u8]) -> Result<Tip<H>> {
        if let Some(Some(tip)) = self.branches.get(token) {
            return Ok(*tip);
        }
        let id = self.resolve(ctx, token)?;
        if self.objects.header(&id)?.0 != ObjectKind::Commit {
            return Err(Error::invalid("expected commit"));
        }
        Ok(Tip { id, tree: self.objects.tree(id)? })
    }
    fn checkpoint(&mut self, ctx: &Context<'_>) -> Result<()> {
        let next = self.objects.store.open_pack(&self.opts.pack, self.opts.threshold)?;
        let pack = std::mem::replace(&mut self.objects.pack, next);
        let _installed = if pack.is_empty() { None } else { Some(pack.finish(&self.opts.install)?) };
        let refs = refs::store::<H>(ctx)?;
        let mut history = ranges::history(ctx, self.objects.store)?;
        for (name, tip) in &self.branches {
            let name = RefName::new(name)?;
            let old = refs.resolve(name)?.id;
            let expected = old.map_or(Expected::Missing, Expected::Id);
            if let (Some(old), Some(new)) = (old, tip)
                && !self.opts.force
                && !history.is_ancestor(old, new.id)?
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
            if let Err(e) = refs::publish_named(ctx, &*refs, edit, false) {
                eprintln!("error: {e}");
                self.failed = true;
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
            if let Err(e) = refs::publish(ctx, &*refs, &edits, false) {
                eprintln!("error: {e}");
                self.failed = true;
            }
        }
        if let Some(path) = &self.opts.export {
            self.marks.save(path)?;
        }
        Ok(())
    }
    fn query(&mut self, ctx: &Context<'_>, line: &[u8], current: Option<&mut Tree<H>>) -> Result<bool> {
        if let Some(mark) = line.strip_prefix(b"get-mark ") {
            writeln!(self.reply, "{}", self.marks.get(mark)?).map_err(output_error)?;
        } else if let Some(token) = line.strip_prefix(b"cat-blob ") {
            let id = self.resolve(ctx, token)?;
            let (kind, size) = self.objects.header(&id)?;
            if kind != ObjectKind::Blob {
                return Err(Error::invalid("expected blob"));
            }
            writeln!(self.reply, "{id} blob {size}").map_err(output_error)?;
            if self.objects.pack.contains(&id) {
                self.objects.pack.copy_blob(&id, &mut self.reply)?;
            } else {
                self.objects.store.stream(&id, &mut self.reply)?;
            }
            self.reply.write_all(b"\n").map_err(output_error)?;
        } else if let Some(args) = line.strip_prefix(b"ls ") {
            let mut other;
            let (tree, path) = if args.starts_with(b"\"") {
                (current.ok_or_else(|| Error::invalid("ls requires a tree"))?, args)
            } else {
                let mut words = args.splitn(2, |&b| b == b' ');
                let id = self.resolve(ctx, words.next().unwrap_or_default())?;
                other = Tree::Stored(self.objects.tree(id)?);
                (&mut other, words.next().ok_or_else(|| Error::invalid("ls requires a path"))?)
            };
            let mut decoded = Vec::new();
            let path = crate::hash_object::unquote(path, &mut decoded)?;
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
