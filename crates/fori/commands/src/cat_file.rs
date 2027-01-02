pub(crate) mod compat;
mod filter;
mod links;
mod mailmap;
mod remote;
use crate::{Context, ExitStatus, output_error, revision};
pub(crate) use filter::Filter;
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_odb::{ObjectStore, Prefix};
use std::ffi::OsString;
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::OsStrExt;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Contents,
    Check,
    Command,
}
enum Request {
    Local { contents: bool },
    Mailmap,
    Remote,
}
struct Batch<'a> {
    mapping: mailmap::Mapping,
    textconv: bool,
    follow: bool,
    mode: Mode,
    format: Vec<Field<'a>>,
    filter: Option<Filter>,
    all: bool,
    unordered: bool,
    buffer: bool,
    input: u8,
    output: u8,
}
#[derive(PartialEq, Eq)]
enum Field<'a> {
    Text(&'a [u8]),
    Name,
    Type,
    Size,
    Disk,
    Base,
    ObjectMode,
    Rest,
}
fn parse_format(mut fmt: &[u8]) -> Result<Vec<Field<'_>>> {
    let mut fields = Vec::new();
    while !fmt.is_empty() {
        let n = fmt.iter().position(|b| *b == b'%').unwrap_or(fmt.len());
        let (text, tail) = fmt.split_at(n);
        if !text.is_empty() {
            fields.push(Field::Text(text));
        }
        let Some(tail) = tail.strip_prefix(b"%") else { break };
        if let Some(atom) = tail.strip_prefix(b"(") {
            let n = atom.iter().position(|b| *b == b')').ok_or_else(|| Error::invalid("invalid batch format"))?;
            let (key, tail) = atom.split_at(n);
            fmt = tail.strip_prefix(b")").ok_or_else(|| Error::invalid("invalid batch format"))?;
            fields.push(match key {
                b"objectname" => Field::Name,
                b"objecttype" => Field::Type,
                b"objectsize" => Field::Size,
                b"objectsize:disk" => Field::Disk,
                b"deltabase" => Field::Base,
                b"objectmode" => Field::ObjectMode,
                b"rest" => Field::Rest,
                _ => return Err(Error::unsupported("batch format atom")),
            });
        } else {
            fields.push(Field::Text(b"%"));
            fmt = tail.strip_prefix(b"%").unwrap_or(tail);
        }
    }
    Ok(fields)
}
const DEFAULT: &[u8] = b"%(objectname) %(objecttype) %(objectsize)";
fn usage(reason: impl std::fmt::Display) -> ExitStatus {
    let _ = writeln!(
        io::stderr().lock(),
        "{reason}\n\nusage: git cat-file <type> <object>\n   or: git cat-file (-e | -p | -t | -s) <object>\n   or: git cat-file (--batch | --batch-check | --batch-command) [--batch-all-objects]"
    );
    ExitStatus::Usage
}
fn ends_options(arg: &OsString) -> bool {
    matches!(arg.as_bytes(), b"--" | b"--end-of-options")
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut mode = None;
    let mut batch = false;
    let mut batch_only = None;
    let mut path = false;
    let mut operands = 0usize;
    let mut choice = None;
    let mut remaining = Vec::new();
    let mut start = 0;
    let mut iter = args.iter().enumerate();
    while let Some((i, arg)) = iter.next() {
        let option = arg.as_bytes();
        if ends_options(arg) {
            break;
        }
        match option.split(|&b| b == b'=').next().unwrap_or_default() {
            b"--batch" | b"--batch-check" | b"--batch-command" => {
                if batch {
                    return Ok(usage("error: only one batch option may be specified"));
                }
                batch = true;
            }
            b"--buffer" | b"--follow-symlinks" | b"--batch-all-objects" | b"-Z" | b"-z" => batch_only = Some(arg),
            b"--filter" => {
                remaining.extend_from_slice(&args[start..i]);
                let Some(spec) = option.strip_prefix(b"--filter=").or_else(|| iter.next().map(|(_, v)| v.as_bytes()))
                else {
                    eprintln!("error: option `filter' requires a value");
                    return Ok(ExitStatus::Usage);
                };
                start = args.len() - iter.len();
                let parsed = filter::Choice::parse(spec)?;
                choice = Some(if choice.is_some() { filter::Choice::Traversal("combine") } else { parsed });
            }
            b"--no-filter" if option == b"--no-filter" => {
                remaining.extend_from_slice(&args[start..i]);
                start = i + 1;
                choice = None;
            }
            _ if matches!(option, b"--allow-unknown-type" | b"--no-allow-unknown-type") => {
                // Git parses the flag but doesn't pass it to object lookups.
                remaining.extend_from_slice(&args[start..i]);
                start = i + 1;
            }
            b"--path" => {
                path = true;
                if option == b"--path" {
                    iter.next();
                }
            }
            b"-e" | b"-p" | b"-s" | b"-t" if mode == Some(option) => {
                remaining.extend_from_slice(&args[start..i]);
                start = i + 1;
            }
            _ if !option.starts_with(b"-") => operands += 1,
            _ => (),
        }
        if matches!(option, b"-e" | b"-p" | b"-s" | b"-t" | b"--textconv" | b"--filters" | b"--batch-all-objects")
            && let Some(first) = mode.replace(option)
            && first != option
        {
            let _ = writeln!(
                io::stderr().lock(),
                "error: {} and {} cannot be used together",
                String::from_utf8_lossy(first),
                arg.to_string_lossy()
            );
            return Ok(ExitStatus::Usage);
        }
    }
    let args = if start == 0 {
        args
    } else {
        remaining.extend_from_slice(&args[start..]);
        &remaining
    };
    let filter = match choice {
        Some(filter::Choice::Traversal(name)) => {
            eprintln!("usage: objects filter not supported: '{name}'");
            return Ok(ExitStatus::Usage);
        }
        Some(filter::Choice::Object(_)) if !batch => {
            eprintln!("usage: objects filter only supported in batch mode");
            return Ok(ExitStatus::Usage);
        }
        Some(filter::Choice::Object(predicate)) => Some(predicate),
        None => None,
    };
    let conversion = matches!(mode, Some(b"--textconv" | b"--filters"));
    if path && !conversion {
        return Ok(usage("fatal: '--path=<path|tree-ish>' needs '--filters' or '--textconv'"));
    }
    if !batch && let Some(arg) = batch_only {
        return Ok(usage(format_args!("fatal: '{}' requires a batch mode", arg.to_string_lossy())));
    }
    if let Some(key) = mode
        && key != b"--batch-all-objects"
    {
        let key = String::from_utf8_lossy(key);
        if batch && !conversion {
            return Ok(usage(format_args!("fatal: '{key}' is incompatible with batch mode")));
        }
        if !batch && !path && !args.iter().any(ends_options) {
            if operands == 0 {
                let kind = if conversion { "rev" } else { "object" };
                return Ok(usage(format_args!("fatal: <{kind}> required with '{key}'")));
            }
            if operands > 1 {
                return Ok(usage("fatal: too many arguments"));
            }
        }
    }
    if conversion && !batch {
        return match ctx.repo.layout.format {
            Format::Sha1 => converted::<Sha1>(ctx, args),
            Format::Sha256 => converted::<Sha256>(ctx, args),
        };
    }
    for arg in args.iter().take_while(|arg| !ends_options(arg)) {
        if matches!(arg.as_bytes().split(|&b| b == b'=').next(), Some(b"--filters" | b"--path")) {
            return Err(Error::unsupported(format!("cat-file {}", arg.to_string_lossy())));
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, args, filter),
        Format::Sha256 => execute::<Sha256>(ctx, args, filter),
    }
}
fn display_blob<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    id: Id<H>,
    mode: u32,
    path: &[u8],
    textconv: bool,
    from_index: bool,
) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    if store.read(&id, &mut data)? != ObjectKind::Blob || mode & 0o170000 != 0o100000 {
        return Ok(data);
    }
    fori_core::RepoPath::new(path)?;
    let mut original = None;
    if !textconv || !from_index {
        let index = crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let mut cleaner =
            fori_work::Cleaner::with_blobs(&ctx.repo, &index.index, |id, buf| store.read(id, buf).map(|_| ()))?;
        let attrs = cleaner.checkout_attributes(path)?;
        let (builtin, filter) = fori_work::checkout::Smudge::recipe(&attrs, &ctx.repo.policies()?.conversion)?;
        if matches!(filter, fori_repo::Attribute::Value(_)) {
            return Err(Error::unsupported("cat-file external filters"));
        }
        if let Some((recipe, eol)) = builtin {
            if textconv {
                original = Some(data.clone());
            }
            let crlf = eol.convert(&data);
            recipe.apply(id, &mut data, &mut Vec::new(), crlf)?;
        }
    }
    if textconv {
        if let Some(drivers) =
            crate::diff_tree::drivers::Drivers::build(Some(ctx), &ctx.repo.config, ctx.root()?, false, true)?
            && drivers.convert_for_display(path, &mut data, mode, Some(id.hex().as_bytes()))?
        {
            drivers.publish(ctx);
            return Ok(data);
        }
        // Without a textconv driver Git falls back to the original blob.
        if let Some(raw) = original {
            return Ok(raw);
        }
    }
    Ok(data)
}

// Single-object cat-file uses GET_OID_ONLY_TO_DIE, unlike the batch reader.
fn single_name(name: &[u8]) -> Result<()> {
    if name.starts_with(b":/") {
        return Err(Error::invalid(format!("Not a valid object name {}", String::from_utf8_lossy(name))));
    }
    Ok(())
}

fn converted<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut path = None;
    let mut name = None;
    let mut textconv = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if ends_options(arg) {
            match args.as_slice() {
                [] => (),
                [arg] if name.is_none() => name = Some(arg.as_bytes()),
                _ => return Ok(ExitStatus::Usage),
            }
            break;
        }
        match arg.as_bytes() {
            b"--textconv" => textconv = true,
            b"--filters" => (),
            b"--path" => path = Some(args.next().ok_or_else(|| Error::invalid("missing path"))?.as_bytes()),
            v if v.starts_with(b"--path=") => path = v.strip_prefix(b"--path="),
            v if v.starts_with(b"-") => return Err(Error::unsupported("cat-file conversion options")),
            v if name.replace(v).is_some() => return Ok(ExitStatus::Usage),
            _ => (),
        }
    }
    let Some(name) = name else { return Ok(ExitStatus::Usage) };
    single_name(name)?;
    let (rev, suffix) = revision::split_path(name);
    let resolved = if let Some(raw) = name.strip_prefix(b":") {
        revision::index_path::<H>(ctx, raw, &mut None)
    } else {
        revision::resolve::<H>(ctx, name)
    };
    let object = String::from_utf8_lossy(rev);
    let resolved = match resolved {
        Ok(r) => r,
        Err(e) if matches!(e.reason(), Reason::Invalid(_)) => {
            if let Some(raw) = suffix {
                if revision::resolve::<H>(ctx, rev).is_err() {
                    return Err(Error::invalid(format!("invalid object name '{object}'.")));
                }
                return Err(Error::invalid(format!(
                    "path '{}' does not exist in '{object}'",
                    String::from_utf8_lossy(raw)
                )));
            }
            return Err(Error::invalid(format!("Not a valid object name {object}")));
        }
        Err(e) => return Err(e),
    };
    let path = path
        .or(suffix)
        .ok_or_else(|| Error::invalid(format!("<object>:<path> required, only <object> '{object}' given")))?;
    let id = crate::ranges::replacements(ctx)?.resolve(resolved.id)?;
    let data = display_blob(
        ctx,
        &ctx.display_objects()?,
        id,
        resolved.mode.unwrap_or(0o100644),
        path,
        textconv,
        name.starts_with(b":"),
    )?;
    ctx.out.write_all(&data).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString], filter: Option<Filter>) -> Result<ExitStatus> {
    let store = ctx.display_objects::<H>()?;
    let mut mapping = mailmap::Mapping::default();
    let end = args.iter().position(ends_options).unwrap_or(args.len());
    let tail = args.get(end + 1..).unwrap_or_default();
    let switch = |arg: &OsString| match arg.as_bytes() {
        b"--use-mailmap" | b"--mailmap" => Some(true),
        b"--no-use-mailmap" | b"--no-mailmap" => Some(false),
        _ => None,
    };
    if let Some(active) = args[..end].iter().filter_map(switch).next_back() {
        mapping.set(ctx, active)?;
    }
    let flags = args[..end].iter().filter(|arg| switch(arg).is_none());
    let mut operands = flags.clone().chain(tail);
    if let (Some(op), Some(name), None) = (operands.next(), operands.next(), operands.next()) {
        if tail.len() == 2 && ObjectKind::from_name(op.as_bytes()).is_none() {
            return Err(Error::invalid(format!("invalid object type \"{}\"", op.to_string_lossy())));
        }
        if !op.as_bytes().starts_with(b"--") && (!name.as_bytes().starts_with(b"-") || !tail.is_empty()) {
            return single(ctx, &store, op.as_bytes(), name.as_bytes(), &mapping);
        }
    }
    if !tail.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    let mut opts = Batch {
        mapping,
        textconv: false,
        follow: false,
        mode: Mode::Check,
        format: Vec::new(),
        filter,
        all: false,
        unordered: false,
        buffer: false,
        input: b'\n',
        output: b'\n',
    };
    let mut selected = false;
    for arg in flags {
        let mut pieces = arg.as_bytes().splitn(2, |b| *b == b'=');
        let key = pieces.next().unwrap_or_default();
        let value = pieces.next();
        match key {
            b"--batch" | b"--batch-check" | b"--batch-command" => {
                if selected {
                    return Ok(ExitStatus::Usage);
                }
                selected = true;
                opts.mode = match key {
                    b"--batch" => Mode::Contents,
                    b"--batch-command" => Mode::Command,
                    _ => Mode::Check,
                };
                opts.format = parse_format(value.unwrap_or(DEFAULT))?;
            }
            _ if value.is_some() => return Ok(ExitStatus::Usage),
            b"--textconv" => opts.textconv = true,
            b"--follow-symlinks" => opts.follow = true,
            b"--batch-all-objects" => opts.all = true,
            b"--buffer" => opts.buffer = true,
            b"--no-buffer" => opts.buffer = false,
            b"--unordered" => opts.unordered = true,
            b"--no-unordered" => opts.unordered = false,
            b"-z" => opts.input = 0,
            b"-Z" => {
                opts.input = 0;
                opts.output = 0;
            }
            _ => return Ok(ExitStatus::Usage),
        }
    }
    if !selected {
        return Ok(ExitStatus::Usage);
    }
    if opts.textconv
        && opts.mode != Mode::Check
        && (opts.all || opts.follow || opts.mode == Mode::Check || opts.mapping.active())
    {
        return Err(Error::unsupported("cat-file textconv batch combination"));
    }
    opts.process(ctx, &store)?;
    Ok(ExitStatus::Success)
}
fn range_not_object(spec: &[u8]) -> bool {
    let (name, _) = revision::split_path(spec);
    name.ends_with(b"^!") || name.ends_with(b"^@") || crate::ranges::parent_range(name).is_ok_and(|r| r.is_some())
}
fn pretty_tree<H: HashKind>(ctx: &mut Context<'_>, data: &[u8]) -> Result<()> {
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut line = Vec::new();
    for entry in fori_diff::TreeIter::<H>::new(data) {
        let entry = entry?;
        let item = entry.item;
        let ty = match item.mode {
            0o040000 => "tree",
            0o160000 => "commit",
            _ => "blob",
        };
        line.clear();
        write!(line, "{:06o} {ty} {}\t", item.mode, item.id).map_err(output_error)?;
        fori_diff::quote_path(&mut line, entry.name, high);
        ctx.line(&line)?;
    }
    Ok(())
}

fn single<H: HashKind>(
    ctx: &mut Context<'_>,
    store: &ObjectStore<H>,
    op: &[u8],
    name: &[u8],
    mapping: &mailmap::Mapping,
) -> Result<ExitStatus> {
    single_name(name)?;
    let logical = if let Some(path) = name.strip_prefix(b":") {
        let mut index = None;
        revision::index_path::<H>(ctx, path, &mut index)
            .or_else(|error| {
                if matches!(error.reason(), Reason::Invalid(message) if message == "Needed a single revision") {
                    revision::diagnose_index(ctx, path, index.as_ref())?;
                }
                Err(error)
            })?
            .id
    } else {
        revision::resolve::<H>(ctx, name).map_err(|error| revision::invalid_object(name, error))?.id
    };
    if op == b"-e" {
        if store.contains(&logical)? {
            return Ok(ExitStatus::Success);
        }
        if crate::submodule::children::partial(&ctx.repo) {
            match crate::transfer::promisor::ensure(ctx, store, vec![logical]) {
                Ok(true) => return Ok(ExitStatus::Success),
                Err(e) if !matches!(e.reason(), fori_core::Reason::Missing(_)) => return Err(e),
                _ => (),
            }
        }
        return Ok(ExitStatus::Failure);
    }
    let replacements = crate::ranges::replacements(ctx)?;
    let mut id = replacements.resolve(logical)?;
    let want = ObjectKind::from_name(op);
    if want.is_none() && !matches!(op, b"-p" | b"-t" | b"-s") {
        return Ok(ExitStatus::Usage);
    }
    let partial = crate::submodule::children::partial(&ctx.repo);
    let mut refreshed = None;
    let mut data = Vec::new();
    let mut visited = std::collections::HashSet::new();
    // A local tag or commit can still point to an omitted blob or tree.
    let store = loop {
        if partial && crate::transfer::promisor::ensure(ctx, refreshed.as_ref().unwrap_or(store), vec![id])? {
            refreshed = Some(ctx.objects::<H>()?);
        }
        let current = refreshed.as_ref().unwrap_or(store);
        let Some(want) = want else { break current };
        if !visited.insert(id) {
            return Err(Error::corrupt("cyclic object replacement"));
        }
        let kind = current.header(&id)?.0;
        if kind == want {
            break current;
        }
        if kind == ObjectKind::Tag {
            current.read(&id, &mut data)?;
            id = Id::parse(
                data.split(|b| *b == b'\n')
                    .next()
                    .and_then(|l| l.strip_prefix(b"object "))
                    .ok_or_else(|| Error::corrupt("bad tag"))?,
            )?;
        } else if want == ObjectKind::Tree && kind == ObjectKind::Commit {
            id = revision::tree(current, id, &mut data)?;
        } else {
            return Err(Error::invalid("unexpected object type"));
        }
        id = replacements.resolve(id)?;
    };
    let mapped = |ctx: &mut Context<'_>, id: Id<H>| -> Result<bool> {
        if !mapping.active() || !mapping.maps(store.header(&id)?.0) {
            return Ok(false);
        }
        let mut raw = Vec::new();
        store.read(&id, &mut raw)?;
        let mut data = Vec::new();
        mapping.rewrite(&raw, &mut data);
        if op == b"-s" {
            ctx.line(data.len().to_string().as_bytes())?;
        } else {
            ctx.out.write_all(&data).map_err(output_error)?;
        }
        Ok(true)
    };
    match op {
        b"-s" | b"-p" if mapped(ctx, id)? => (),
        b"-t" => ctx.line(store.header(&id)?.0.name().as_bytes())?,
        b"-s" => ctx.line(store.header(&id)?.1.to_string().as_bytes())?,
        b"-p" if store.header(&id)?.0 == ObjectKind::Tree => {
            let mut data = Vec::new();
            store.read(&id, &mut data)?;
            pretty_tree::<H>(ctx, &data)?;
        }
        b"-p" => {
            store.stream(&id, &mut ctx.out)?;
        }
        _ => {
            if !mapped(ctx, id)? {
                // As in --batch, verify packed bodies before output.
                store.reader().display(&id, &mut ctx.out, |_, actual, _| {
                    if Some(actual) == want { Ok(()) } else { Err(Error::invalid("unexpected object type")) }
                })?;
            }
        }
    }
    Ok(ExitStatus::Success)
}
struct Answers<'a, H: HashKind> {
    index: Option<crate::stage::Snapshot<H>>,
    reader: fori_odb::Reader<'a, H>,
    storage_order: fori_odb::StorageOrder<H>,
    replacements: &'a fori_history::Overrides<H>,
    bytes: Vec<u8>,
    /// Bytes of all answers so far, to judge whether bodies repay workers.
    sent: u64,
}

/// Bodies of requests that have already arrived, read and verified by workers.
struct Ahead<'a, H: HashKind> {
    workers: Vec<(fori_odb::Reader<'a, H>, fori_odb::Batch<H>)>,
    ids: Vec<(Id<H>, Id<H>)>,
}
impl<'a, H: HashKind> Ahead<'a, H> {
    /// Collect the complete lines of the input that are full object names.
    /// Never wait for more input: a client may want this answer first.
    fn collect(&mut self, input: &[u8], end: u8, replacements: &fori_history::Overrides<H>) -> Result<usize> {
        self.ids.clear();
        let mut used = 0;
        for line in input.split_inclusive(|&b| b == end) {
            let Some(id) = line.strip_suffix(&[end]).and_then(Id::<H>::from_hex) else { break };
            // A missing object is reported as it was spelled.
            if !line.starts_with(id.hex().as_str().as_bytes()) {
                break;
            }
            self.ids.push((id, replacements.resolve(id)?));
            used += line.len();
        }
        Ok(used)
    }
    /// Emit in request order. Anything but a verified body is left to the
    /// ordinary request, at its own turn.
    fn answer(
        &mut self,
        store: &'a ObjectStore<H>,
        mut emit: impl FnMut(Id<H>, Option<(ObjectKind, &[u8])>) -> Result<()>,
    ) -> Result<()> {
        self.workers.resize_with(fori_core::threads(4), || (store.reader(), fori_odb::Batch::new(4 << 20)));
        let size = self.ids.len().div_ceil(self.workers.len());
        std::thread::scope(|scope| {
            let mut tasks = Vec::new();
            for (ids, worker) in self.ids.chunks(size).zip(&mut self.workers) {
                let read = move || {
                    let worker = worker;
                    let (reader, batch) = (&mut worker.0, &mut worker.1);
                    let actual: Vec<_> = ids.iter().map(|(_, actual)| *actual).collect();
                    (ids, reader.read_into(&actual, batch))
                };
                let task = std::thread::Builder::new().spawn_scoped(scope, read);
                tasks.push(task.map_err(|e| Error::io("start object reader", "batch", e))?);
            }
            for task in tasks {
                let (ids, bodies) = task.join().map_err(|_| Error::invalid("object reader failed"))?;
                for ((id, _), body) in ids.iter().zip(bodies) {
                    emit(
                        *id,
                        if let Ok(fori_odb::Body::Bytes(kind, data)) = body { Some((kind, data)) } else { None },
                    )?;
                }
            }
            Ok(())
        })
    }
}

// Keep a normal answer together, but stream large blobs.
struct Answer<'a> {
    bytes: &'a mut Vec<u8>,
    sent: &'a mut u64,
    out: &'a mut dyn Write,
}
impl Write for Answer<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        *self.sent += buf.len() as u64;
        if self.bytes.len().saturating_add(buf.len()) > 128 * 1024 {
            self.flush()?;
            return self.out.write_all(buf).map(|()| buf.len());
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.write_all(self.bytes)?;
        self.bytes.clear();
        Ok(())
    }
}
fn missing_batch_info(err: &Error) -> bool {
    matches!(err.reason(), Reason::Missing(_) | Reason::Corrupt(_) | Reason::Io { action: "read loose object", .. })
}

impl Batch<'_> {
    fn check_all_headers<H: HashKind>(
        &self,
        reader: &mut fori_odb::Reader<'_, H>,
        ids: &[Id<H>],
        out: &mut dyn Write,
    ) -> Result<()> {
        // A large pack exceeds the reader's block cache. Read bounded pages
        // in offset order, but keep the public listing in object ID order.
        // A small page revisits most of a large pack in each pass. Keep
        // metadata, not bodies, so a page can cover a typical full pack.
        for page in ids.chunks(512 * 1024) {
            for (&id, info) in page.iter().zip(reader.headers_in_pack_order(page)?) {
                match info {
                    Ok((kind, size)) => write!(out, "{id} {} {size}", kind.name()),
                    Err(e) if missing_batch_info(&e) => write!(out, "{id} missing"),
                    Err(e) => return Err(e),
                }
                .and_then(|()| out.write_all(&[self.output]))
                .map_err(output_error)?;
            }
        }
        Ok(())
    }

    fn process<H: HashKind>(&mut self, ctx: &mut Context<'_>, store: &ObjectStore<H>) -> Result<()> {
        let replacements = if self.all { Default::default() } else { crate::ranges::replacements(ctx)? };
        let mut answers = Answers {
            index: None,
            reader: store.reader(),
            storage_order: Default::default(),
            replacements: &replacements,
            bytes: Vec::new(),
            sent: 0,
        };
        if self.all {
            let contents = self.mode == Mode::Contents;
            let header = contents
                || self.filter.is_some()
                || self.format.iter().any(|field| matches!(field, Field::Type | Field::Size | Field::Base));
            answers.reader.batch_metadata(header);
            let names_only = !header && !self.format.contains(&Field::Disk);
            let size_only = !contents
                && self.filter.is_none()
                && !self.mapping.active()
                && self.format.contains(&Field::Size)
                && !self.format.iter().any(|field| matches!(field, Field::Type | Field::Base | Field::Disk));
            let mut ids = store.all_ids()?;
            if ids.len() > 32_768
                && self.mode == Mode::Check
                && !self.unordered
                && self.filter.is_none()
                && !self.mapping.active()
                && matches!(
                    self.format.as_slice(),
                    [Field::Name, Field::Text(b" "), Field::Type, Field::Text(b" "), Field::Size]
                )
            {
                return self.check_all_headers(&mut answers.reader, &ids, ctx.out);
            }
            if self.unordered {
                store.sort_by_place(&mut ids)?;
            }
            for id in ids {
                let projection = if names_only {
                    None
                } else {
                    let Err(err) = self.emit(ctx, store, (id, None, b""), None, (contents, None), &mut answers) else {
                        continue;
                    };
                    // A failed check has emitted no bytes. Never append a missing
                    // record to a partially streamed body or hide an output error.
                    if contents || !missing_batch_info(&err) {
                        return Err(err);
                    }
                    if size_only
                        && matches!(err.reason(), Reason::Corrupt(_))
                        && let Some(size) = answers.reader.untyped_batch_size(&id)?
                    {
                        Some(size)
                    } else {
                        write!(ctx.out, "{id} missing").map_err(output_error)?;
                        ctx.out.write_all(&[self.output]).map_err(output_error)?;
                        continue;
                    }
                };
                // An all-object listing has neither a path mode nor trailing input.
                let line = &mut answers.bytes;
                line.clear();
                for field in &self.format {
                    match (field, projection) {
                        (Field::Text(text), _) => line.extend_from_slice(text),
                        (Field::Name, _) => line.extend_from_slice(id.hex().as_str().as_bytes()),
                        (Field::Size, Some(size)) => write!(line, "{size}").map_err(output_error)?,
                        (Field::Rest | Field::ObjectMode, _) => (),
                        _ => return Err(Error::invalid("missing batch object metadata")),
                    }
                }
                line.push(self.output);
                ctx.out.write_all(line).map_err(output_error)?;
            }
            return Ok(());
        }
        let mut stdin = io::BufReader::new(io::stdin().lock());
        let mut input = Vec::new();
        let mut queued = Vec::new();
        let mut specs = Vec::new();
        let mut ahead = Ahead { workers: Vec::new(), ids: Vec::new() };
        let plain = self.mode == Mode::Contents
            && self.filter.is_none()
            && !self.textconv
            && !self.mapping.active()
            && !self.format.contains(&Field::Rest);
        let mut count = 0;
        loop {
            // Starting workers costs as much as reading some hundred kilobytes.
            if plain && count >= 32 && answers.sent / count >= 4096 {
                let used = ahead.collect(stdin.buffer(), self.input, &replacements)?;
                if ahead.ids.len() >= 32 {
                    count += ahead.ids.len() as u64;
                    ahead.answer(store, |id, body| {
                        if body.is_some() {
                            self.emit(ctx, store, (id, None, b""), None, (true, body), &mut answers)?;
                        } else {
                            let request = Request::Local { contents: true };
                            self.request(ctx, store, id.hex().as_str().as_bytes(), request, &mut answers)?;
                        }
                        if self.buffer { Ok(()) } else { ctx.out.flush().map_err(output_error) }
                    })?;
                    stdin.consume(used);
                    continue;
                }
            }
            count += 1;
            input.clear();
            let eof = stdin.read_until(self.input, &mut input).map_err(|e| Error::io("read", "stdin", e))? == 0;
            if input.last() == Some(&self.input) {
                input.pop();
                if self.input == b'\n' && input.last() == Some(&b'\r') {
                    input.pop();
                }
            }
            // Buffered commands are resolved at flush, not when the request arrives.
            if eof || (self.mode == Mode::Command && self.buffer && input == b"flush") {
                for (request, range) in queued.drain(..) {
                    let spec = specs.get(range).ok_or_else(|| Error::invalid("invalid batch request"))?;
                    self.request(ctx, store, spec, request, &mut answers)?;
                }
                specs.clear();
                if eof {
                    break;
                }
                ctx.out.flush().map_err(output_error)?;
                continue;
            }
            let (request, spec) = match self.mode {
                Mode::Contents => (Request::Local { contents: true }, input.as_slice()),
                Mode::Check => (Request::Local { contents: false }, input.as_slice()),
                Mode::Command => {
                    if let Some(s) = input.strip_prefix(b"contents ") {
                        (Request::Local { contents: true }, s)
                    } else if let Some(s) = input.strip_prefix(b"info ") {
                        (Request::Local { contents: false }, s)
                    } else if let Some(s) = input.strip_prefix(b"mailmap ") {
                        (Request::Mailmap, s)
                    } else if let Some(s) = input.strip_prefix(b"remote-object-info ") {
                        (Request::Remote, s)
                    } else {
                        let text = String::from_utf8_lossy(&input);
                        let reason = match input.as_slice() {
                            [] => "empty command in input".into(),
                            [c, ..] if c.is_ascii_whitespace() => format!("whitespace before command: '{text}'"),
                            b"flush" => "flush is only for --buffer mode".into(),
                            s if s.starts_with(b"flush") => "flush takes no arguments".into(),
                            s if s.starts_with(b"info") => "info requires arguments".into(),
                            s if s.starts_with(b"contents") => "contents requires arguments".into(),
                            _ => format!("unknown command: '{text}'"),
                        };
                        return Err(Error::invalid(reason));
                    }
                }
            };
            if self.mode == Mode::Command && self.buffer {
                let start = specs.len();
                specs.extend_from_slice(spec);
                queued.push((request, start..specs.len()));
            } else {
                self.request(ctx, store, spec, request, &mut answers)?;
                if !self.buffer {
                    ctx.out.flush().map_err(output_error)?;
                }
            }
        }
        Ok(())
    }
    fn request<H: HashKind>(
        &mut self,
        ctx: &mut Context<'_>,
        store: &ObjectStore<H>,
        spec: &[u8],
        request: Request,
        answers: &mut Answers<'_, H>,
    ) -> Result<()> {
        let contents = match request {
            Request::Local { contents } => contents,
            Request::Remote => return self.remote::<H>(ctx, spec),
            Request::Mailmap => {
                let active = fori_repo::config_boolean(Some(spec)).map_err(|_| {
                    Error::invalid(format!("mailmap: invalid boolean '{}'", String::from_utf8_lossy(spec)))
                })?;
                return self.mapping.set(ctx, active);
            }
        };
        let (spec, rest) = if self.mode != Mode::Command && (self.textconv || self.format.contains(&Field::Rest)) {
            spec.iter().position(|b| matches!(b, b' ' | b'\t')).map_or((spec, None), |n| {
                let (name, rest) = spec.split_at(n);
                (name, Some(rest.trim_ascii_start()))
            })
        } else {
            (spec, None)
        };
        let mut ambiguous = false;
        let mut mode = None;
        let id = if spec.is_empty() {
            None
        } else if let Some(id) = Id::from_hex(spec) {
            Some(id)
        } else {
            let resolved = match spec.strip_prefix(b":") {
                Some(path) => revision::index_path(ctx, path, &mut answers.index),
                None if self.follow => match links::resolve(ctx, answers, spec, self.output) {
                    Ok(None) => return Ok(()),
                    Ok(Some(rev)) => Ok(rev),
                    Err(e) => Err(e),
                },
                None => revision::resolve_as::<H>(ctx, spec, revision::ambiguity::Hint::Any, true),
            };
            match resolved {
                Ok(r) => {
                    mode = r.mode;
                    Some(r.id)
                }
                Err(e) if crate::rev_parse::mark_failure(&e) => return Err(e),
                Err(e)
                    if matches!(e.reason(), Reason::Invalid(_))
                        || matches!(e.reason(), Reason::Unsupported(message) if message == "revision suffix")
                            && range_not_object(spec) =>
                {
                    ambiguous = store.find_prefix(spec)? == Prefix::Ambiguous;
                    None
                }
                Err(e) => return Err(e),
            }
        };
        let missing = match id {
            None => true,
            Some(id) => match self.emit(ctx, store, (id, mode, spec), rest, (contents, None), answers) {
                Ok(()) => false,
                Err(e) if matches!(e.reason(), Reason::Missing(_)) => {
                    // Another process may have added an alternate since this long-running
                    // batch opened its reader. Only rescan on a miss.
                    let fetched = contents
                        && !self.textconv
                        && crate::submodule::children::partial(&ctx.repo)
                        && crate::transfer::promisor::ensure(ctx, store, vec![answers.replacements.resolve(id)?])?;
                    if fetched || store.dirs().any(|dir| dir.join("info/alternates").is_file()) {
                        let fresh = ctx.objects::<H>()?;
                        if fetched || fresh.dirs().ne(store.dirs()) {
                            let mut retry = Answers {
                                index: None,
                                reader: fresh.reader(),
                                storage_order: Default::default(),
                                replacements: answers.replacements,
                                bytes: Vec::new(),
                                sent: 0,
                            };
                            match self.emit(ctx, &fresh, (id, mode, spec), rest, (contents, None), &mut retry) {
                                Ok(()) => return Ok(()),
                                Err(e) if matches!(e.reason(), Reason::Missing(_)) => (),
                                Err(e) => return Err(e),
                            }
                        }
                    }
                    true
                }
                Err(e) => return Err(e),
            },
        };
        if missing {
            ctx.out.write_all(spec).map_err(output_error)?;
            ctx.out.write_all(if ambiguous { b" ambiguous" } else { b" missing" }).map_err(output_error)?;
            ctx.out.write_all(&[self.output]).map_err(output_error)?;
        }
        Ok(())
    }
    fn emit<H: HashKind>(
        &self,
        ctx: &mut Context<'_>,
        store: &ObjectStore<H>,
        (id, mode, spec): (Id<H>, Option<u32>, &[u8]),
        rest: Option<&[u8]>,
        (contents, body): (bool, Option<(ObjectKind, &[u8])>),
        answers: &mut Answers<'_, H>,
    ) -> Result<()> {
        let Answers { reader, storage_order, replacements, bytes, sent, .. } = answers;
        let actual = replacements.resolve(id)?;
        let mut header = None;
        if let Some(filter) = &self.filter {
            let (kind, size) = reader.header(&actual)?;
            if filter.excludes(kind, size) {
                if !self.all {
                    ctx.out
                        .write_all(spec)
                        .and_then(|()| ctx.out.write_all(b" excluded"))
                        .and_then(|()| ctx.out.write_all(&[self.output]))
                        .map_err(output_error)?;
                }
                return Ok(());
            }
            header = Some((kind, size));
        }
        bytes.clear();
        let mut prefix = |out: &mut Answer<'_>, kind: ObjectKind, size: u64| -> Result<()> {
            let line = &mut *out.bytes;
            let storage = if self.format.contains(&Field::Disk) || self.format.contains(&Field::Base) {
                if self.all { store.storage(&actual)? } else { store.display_storage(&actual, storage_order)? }
            } else {
                (0, Id::null())
            };
            for field in &self.format {
                match field {
                    Field::Text(text) => line.extend_from_slice(text),
                    Field::Name => line.extend_from_slice(id.hex().as_str().as_bytes()),
                    Field::Type => line.extend_from_slice(kind.name().as_bytes()),
                    Field::Size => write!(line, "{size}").map_err(output_error)?,
                    Field::Disk => write!(line, "{}", storage.0).map_err(output_error)?,
                    Field::Base => write!(line, "{}", storage.1).map_err(output_error)?,
                    Field::ObjectMode => {
                        if let Some(bits) = mode {
                            write!(line, "{bits:06o}").map_err(output_error)?;
                        }
                    }
                    Field::Rest => line.extend_from_slice(rest.unwrap_or_default()),
                }
            }
            line.push(self.output);
            Ok(())
        };
        if self.textconv && contents {
            let (kind, size) = reader.header(&actual)?;
            header = Some((kind, size));
            if kind == ObjectKind::Blob {
                let data = rest
                    .filter(|p| !p.is_empty())
                    .map(|path| display_blob(ctx, store, actual, 0o100644, path, true, false))
                    .transpose()?;
                if data.is_some() || rest.is_none() {
                    let mut answer = Answer { bytes, sent, out: ctx.out };
                    prefix(&mut answer, kind, size)?;
                    if let Some(data) = data {
                        answer.write_all(&data).map_err(output_error)?;
                        answer.bytes.push(self.output);
                        return answer.flush().map_err(output_error);
                    }
                    answer.flush().map_err(output_error)?;
                    return Err(Error::invalid(format!("missing path for '{id}'")));
                }
            }
        }
        let mut answer = Answer { bytes, sent, out: ctx.out };
        if self.mapping.active() && (contents || self.format.contains(&Field::Size)) {
            let (kind, size) = match header {
                Some(value) => value,
                None => reader.header(&actual)?,
            };
            if self.mapping.maps(kind) {
                let mut raw = Vec::new();
                reader.read(&actual, &mut raw)?;
                let mut data = Vec::new();
                self.mapping.rewrite(&raw, &mut data);
                prefix(&mut answer, kind, data.len() as u64)?;
                if contents {
                    answer.write_all(&data).map_err(output_error)?;
                    answer.bytes.push(self.output);
                }
                return answer.flush().map_err(output_error);
            }
            header = Some((kind, size));
        }
        if contents {
            if let Some((kind, data)) = body {
                prefix(&mut answer, kind, data.len() as u64)?;
                answer.write_all(data).map_err(output_error)?;
            } else {
                reader.display(&actual, &mut answer, prefix)?;
            }
            answer.bytes.push(self.output);
        } else {
            let (kind, size) = match header {
                Some(info) => info,
                None => reader.header(&actual)?,
            };
            prefix(&mut answer, kind, size)?;
        }
        answer.flush().map_err(output_error)
    }
}
