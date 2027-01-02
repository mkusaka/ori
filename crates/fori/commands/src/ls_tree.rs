use crate::{
    Context, ExitStatus,
    ls_files::format::{self, Field},
    output_error, revision,
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_diff::{Item, TreeIter};
use fori_history::{Overrides, Peel};
use fori_odb::ObjectStore;
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Long,
    Name,
    Status,
    Object,
}

#[derive(Default)]
struct Options<'a> {
    recurse: bool,
    trees_only: bool,
    show_trees: bool,
    full_name: bool,
    full_tree: bool,
    zero: bool,
    abbrev: Option<Option<usize>>,
    mode: Option<Mode>,
    format: Option<&'a [u8]>,
    tree: Option<&'a [u8]>,
    paths: Vec<&'a [u8]>,
}

impl<'a> Options<'a> {
    fn mode(&mut self, mode: Mode) -> bool {
        if let Some(prev) = self.mode.replace(mode).filter(|&prev| prev != mode) {
            let name = |mode| match mode {
                Mode::Long => "--long",
                Mode::Name => "--name-only",
                Mode::Status => "--name-status",
                Mode::Object => "--object-only",
            };
            eprintln!("error: options '{}' and '{}' cannot be used together", name(mode), name(prev));
            return false;
        }
        true
    }

    fn parse(&mut self, args: &'a [OsString]) -> Result<bool> {
        let mut flags = true;
        let mut args = args.iter().map(|s| s.as_bytes());
        while let Some(arg) = args.next() {
            if !flags || !arg.starts_with(b"-") || arg == b"-" {
                if self.tree.is_none() {
                    self.tree = Some(arg);
                } else {
                    self.paths.push(arg);
                }
                continue;
            }
            match arg {
                b"--" | b"--end-of-options" => flags = false,
                b"--full-name" => self.full_name = true,
                b"--no-full-name" => self.full_name = false,
                b"--full-tree" => self.full_tree = true,
                b"--no-full-tree" => self.full_tree = false,
                b"--name-only" if self.mode(Mode::Name) => (),
                b"--name-status" if self.mode(Mode::Status) => (),
                b"--object-only" if self.mode(Mode::Object) => (),
                b"--long" if self.mode(Mode::Long) => (),
                b"--format" => {
                    self.format = args.next();
                    if self.format.is_none() {
                        return Ok(false);
                    }
                }
                b"--abbrev" => self.abbrev = Some(None),
                b"--no-abbrev" => self.abbrev = None,
                value if value.starts_with(b"--format=") => self.format = value.strip_prefix(b"--format="),
                value if value.starts_with(b"--abbrev=") => {
                    let Some(n) = value.strip_prefix(b"--abbrev=").and_then(|v| revision::number(v).ok()) else {
                        return Ok(false);
                    };
                    self.abbrev = (n != 0).then_some(Some(n.max(4)));
                }
                [b'-', b'-', ..] => return Ok(false),
                [b'-', short @ ..] => {
                    for c in short {
                        match c {
                            b'r' => self.recurse = true,
                            b'd' => self.trees_only = true,
                            b't' => self.show_trees = true,
                            b'z' => self.zero = true,
                            b'l' if self.mode(Mode::Long) => (),
                            _ => return Ok(false),
                        }
                    }
                }
                _ => return Ok(false),
            }
        }
        self.show_trees |= self.recurse && self.trees_only;
        Ok(true)
    }

    fn fields(&self) -> Result<Vec<Field>> {
        // Git builtin/ls-tree.c: equivalent formats for the built-in layouts.
        let raw = self.format.unwrap_or(match self.mode {
            None => b"%(objectmode) %(objecttype) %(objectname)%x09%(path)",
            Some(Mode::Long) => b"%(objectmode) %(objecttype) %(objectname) %(objectsize:padded)%x09%(path)",
            Some(Mode::Name | Mode::Status) => b"%(path)",
            Some(Mode::Object) => b"%(objectname)",
        });
        let fields = format::parse(raw).map_err(|_| Error::invalid("invalid ls-tree format"))?;
        if fields.iter().any(|f| matches!(f, Field::Stage | Field::Eol(_))) {
            return Err(Error::invalid("invalid ls-tree field"));
        }
        Ok(fields)
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    if !opts.parse(args)? {
        return Ok(ExitStatus::Usage);
    }
    if opts.mode.is_some() && opts.format.is_some() {
        eprintln!("fatal: --format can't be combined with other format-altering options\n");
        return crate::help::usage_error(b"ls-tree");
    }
    if opts.tree.is_none() {
        return crate::help::usage_error(b"ls-tree");
    }
    match ctx.repo.layout.format {
        Format::Sha1 => list::<Sha1>(ctx, opts),
        Format::Sha256 => list::<Sha256>(ctx, opts),
    }
}

fn specs(ctx: &Context<'_>, prefix: &[u8], paths: &[&[u8]]) -> Result<Vec<Vec<u8>>> {
    let mut specs = Vec::new();
    if paths.is_empty() && !prefix.is_empty() {
        specs.push(prefix.to_vec());
    }
    for &arg in paths {
        let defaults = ctx.repo.config.pathspec_defaults.resolved()?;
        if defaults.icase || defaults.glob && !arg.starts_with(b":(literal)") {
            let magic = if defaults.icase { "icase" } else { "glob" };
            return Err(Error::invalid(format!(
                "{}: pathspec magic not supported by this command: '{}'",
                String::from_utf8_lossy(arg),
                magic
            )));
        }
        let (base, path) = if defaults.literal == Some(true) && !arg.starts_with(b"/") {
            (prefix, arg)
        } else if let Some(raw) = arg.strip_prefix(b":/").or_else(|| arg.strip_prefix(b":(top)")) {
            (&[][..], raw)
        } else if let Some(raw) = arg.strip_prefix(b":(literal)") {
            (prefix, raw)
        } else if arg.starts_with(b"/") {
            let path = crate::ls_files::within(ctx.root()?, std::path::Path::new(std::ffi::OsStr::from_bytes(arg)))?;
            (&[][..], path.as_os_str().as_bytes())
        } else if matches!(arg, [b':', b'(' | b'!' | b'^', ..]) {
            return Err(Error::unsupported("ls-tree pathspec magic"));
        } else {
            (prefix, arg.strip_prefix(b":").unwrap_or(arg))
        };
        let mut name = revision::prefix_path(base, path)?;
        if !name.is_empty() && (path.ends_with(b"/") || path == b"." || path.ends_with(b"/.")) {
            name.push(b'/');
        }
        specs.push(name);
    }
    Ok(specs)
}

fn list<H: HashKind>(ctx: &mut Context<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let prefix = if opts.full_tree { &[][..] } else { &ctx.repo.layout.prefix };
    let specs = specs(ctx, prefix, &opts.paths)?;
    let fields = opts.fields()?;
    let objects = ctx.display_objects::<H>()?;
    let mut loaded = false;
    let name = opts.tree.ok_or_else(|| Error::invalid("missing tree"))?;
    let target = revision::parse_arg::<H>(ctx, name, revision::ambiguity::Hint::Any, true, &mut loaded)?.id;
    let mut scratch = Vec::new();
    let replacements = crate::ranges::replacements(ctx)?;
    let (id, kind) = replacements.peel(&objects, target, Peel::Tags, &mut scratch)?;
    let (tree, replacements) = if !loaded && kind == ObjectKind::Commit {
        let mut history = crate::ranges::history_with(ctx, &objects, replacements)?;
        let pos = history.position(id)?;
        (history.get(pos)?.tree, history.into_overrides())
    } else {
        let tree = replacements.peel(&objects, id, Peel::To(ObjectKind::Tree), &mut scratch)?.0;
        (tree, replacements)
    };
    let width = match opts.abbrev {
        Some(None) => revision::minimum(&ctx.repo.config, &objects)?,
        Some(Some(n)) => n,
        None => usize::MAX,
    };
    let mut listing = Listing {
        objects: &objects,
        replacements,
        out: ctx.out,
        fields,
        specs,
        width,
        prefix: if opts.full_name { &[] } else { prefix },
        high: ctx.repo.config.boolean("core.quotepath", true)?,
        opts,
        path: Vec::new(),
        relative: Vec::new(),
        line: Vec::new(),
        buffers: vec![scratch],
    };
    let limit = usize::try_from(ctx.repo.config.integer("core.maxtreedepth", 2048)?)
        .map_err(|_| Error::invalid("invalid maximum tree depth"))?;
    listing.walk(tree, limit)
}

struct Listing<'a, H: HashKind> {
    objects: &'a ObjectStore<H>,
    replacements: Overrides<H>,
    out: &'a mut dyn Write,
    fields: Vec<Field>,
    specs: Vec<Vec<u8>>,
    width: usize,
    prefix: &'a [u8],
    high: bool,
    opts: Options<'a>,
    path: Vec<u8>,
    relative: Vec<u8>,
    line: Vec<u8>,
    buffers: Vec<Vec<u8>>,
}

impl<H: HashKind> Listing<'_, H> {
    fn walk(&mut self, tree: Id<H>, limit: usize) -> Result<ExitStatus> {
        let mut reader = self.objects.reader();
        let mut parents = Vec::new();
        let mut next = Some(tree);
        'walk: loop {
            let (data, base, resume) = if let Some(id) = next.take() {
                if parents.len() > limit {
                    eprintln!("error: exceeded maximum allowed tree depth");
                    return Ok(ExitStatus::Failure);
                }
                let mut data = self.buffers.pop().unwrap_or_default();
                if reader.read(&self.replacements.resolve(id)?, &mut data)? != ObjectKind::Tree {
                    return Err(Error::corrupt("expected tree"));
                }
                (data, self.path.len(), None)
            } else if let Some(parent) = parents.pop() {
                parent
            } else {
                return Ok(ExitStatus::Success);
            };
            // Replay just the directory record so the iterator still checks
            // ordering against the next sibling after a descent.
            let mut rows =
                TreeIter::<H>::new(data.get(resume.unwrap_or(0)..).ok_or_else(|| Error::corrupt("tree offset"))?);
            if resume.is_some() {
                rows.next().transpose()?;
            }
            while rows.remaining() != 0 {
                let offset = data.len().saturating_sub(rows.remaining());
                let entry = rows.next().ok_or_else(|| Error::corrupt("tree entry"))??;
                self.path.truncate(base);
                self.path.extend_from_slice(entry.name);
                let dir = entry.item.mode == 0o040000;
                let mut selected = self.specs.is_empty();
                let mut descend = dir && self.opts.recurse;
                for spec in &self.specs {
                    let path = self.path.as_slice();
                    if dir && spec.strip_prefix(path).is_some_and(|tail| tail.starts_with(b"/")) {
                        selected = true;
                        descend = true;
                    } else if spec.is_empty()
                        || entry.item.mode == 0o160000 && spec.strip_suffix(b"/") == Some(path)
                        || path
                            .strip_prefix(spec.as_slice())
                            .is_some_and(|tail| tail.is_empty() || spec.ends_with(b"/") || tail.starts_with(b"/"))
                    {
                        selected = true;
                    }
                }
                if !selected {
                    continue;
                }
                if (!descend || self.opts.show_trees) && (dir || entry.item.mode == 0o160000 || !self.opts.trees_only) {
                    self.emit(entry.item, &mut reader)?;
                }
                if descend {
                    self.path.push(b'/');
                    next = Some(entry.item.id);
                    parents.push((data, base, Some(offset)));
                    continue 'walk;
                }
            }
            self.buffers.push(data);
        }
    }

    fn emit(&mut self, item: Item<H>, reader: &mut fori_odb::Reader<'_, H>) -> Result<()> {
        let kind = match item.mode {
            0o040000 => "tree",
            0o160000 => "commit",
            _ => "blob",
        };
        let hex = item.id.hex();
        let id = if self.width < hex.as_bytes().len() {
            revision::abbreviated(self.objects, item.id, &hex, self.width)?
        } else {
            hex.as_bytes()
        };
        let line = &mut self.line;
        line.clear();
        for field in &self.fields {
            match field {
                Field::Text(text) => line.extend_from_slice(text),
                Field::Mode => write!(line, "{:06o}", item.mode).map_err(output_error)?,
                Field::Type => line.extend_from_slice(kind.as_bytes()),
                Field::Name => line.extend_from_slice(id),
                Field::Size(padded) => {
                    let width = if *padded { 7 } else { 0 };
                    if kind == "blob" {
                        let size = reader.header(&self.replacements.resolve(item.id)?)?.1;
                        write!(line, "{size:>width$}").map_err(output_error)?;
                    } else {
                        write!(line, "{:>width$}", "-").map_err(output_error)?;
                    }
                }
                Field::Path => {
                    let path = relative(&self.path, self.prefix, &mut self.relative);
                    if self.opts.zero {
                        line.extend_from_slice(path);
                    } else {
                        fori_diff::quote_path(line, path, self.high);
                    }
                }
                Field::Stage | Field::Eol(_) => return Err(Error::invalid("invalid ls-tree field")),
            }
        }
        line.push(if self.opts.zero { 0 } else { b'\n' });
        self.out.write_all(line).map_err(output_error)
    }
}

fn relative<'a>(mut path: &'a [u8], prefix: &[u8], buf: &'a mut Vec<u8>) -> &'a [u8] {
    if prefix.strip_suffix(b"/") == Some(path) {
        return b"./";
    }
    if let Some(tail) = path.strip_prefix(prefix) {
        return tail;
    }
    buf.clear();
    for dir in prefix.split_inclusive(|&b| b == b'/') {
        if buf.is_empty()
            && let Some(tail) = path.strip_prefix(dir)
        {
            path = tail;
        } else {
            buf.extend_from_slice(b"../");
        }
    }
    buf.extend_from_slice(path);
    buf
}
