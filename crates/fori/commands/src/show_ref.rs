use crate::{Context, ExitStatus, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_refs::{Peel, RefName, RefStore};
use std::{
    ffi::OsString,
    io::{self, BufRead, Write},
    os::unix::ffi::OsStrExt,
};

#[derive(Default)]
struct Options<'a> {
    branches: bool,
    tags: bool,
    head: bool,
    verify: bool,
    exists: bool,
    quiet: bool,
    hash: bool,
    dereference: bool,
    abbrev: Option<usize>,
    exclude: Option<&'a [u8]>,
    patterns: Vec<&'a [u8]>,
}

pub(crate) fn exists(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let args = match args.split_first() {
        Some((arg, rest)) if arg == "--" => rest,
        Some((arg, _)) if arg.as_bytes().starts_with(b"-") => return Ok(ExitStatus::Usage),
        _ => args,
    };
    let [name] = args else { return Err(Error::invalid("'git refs exists' requires a reference")) };
    let opts = Options { exists: true, patterns: vec![name.as_bytes()], ..Options::default() };
    match ctx.repo.layout.format {
        Format::Sha1 => list::<Sha1>(ctx, &opts),
        Format::Sha256 => list::<Sha256>(ctx, &opts),
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Options::default();
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        match arg {
            b"--" => {
                opts.patterns.extend(args);
                break;
            }
            b"--head" => opts.head = true,
            b"--heads" | b"--branches" => opts.branches = true,
            b"--tags" => opts.tags = true,
            b"--verify" => opts.verify = true,
            b"--exists" => opts.exists = true,
            b"--quiet" | b"-q" => opts.quiet = true,
            b"--dereference" | b"-d" => opts.dereference = true,
            b"--hash" | b"-s" => opts.hash = true,
            b"--abbrev" => opts.abbrev = Some(0),
            b"--exclude-existing" => opts.exclude = Some(b""),
            _ if arg.starts_with(b"--exclude-existing=") => opts.exclude = arg.strip_prefix(b"--exclude-existing="),
            _ if arg.starts_with(b"--hash=") || arg.starts_with(b"--abbrev=") => {
                opts.hash |= arg.starts_with(b"--hash=");
                opts.abbrev = Some(revision::number(arg.rsplit(|&b| b == b'=').next().unwrap_or_default())?);
            }
            _ if arg.starts_with(b"-") => return Err(Error::unsupported("show-ref option")),
            _ => opts.patterns.push(arg),
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => list::<Sha1>(ctx, &opts),
        Format::Sha256 => list::<Sha256>(ctx, &opts),
    }
}

fn list<H: HashKind>(ctx: &mut Context<'_>, opts: &Options<'_>) -> Result<ExitStatus> {
    let modes = [(opts.exclude.is_some(), "--exclude-existing"), (opts.verify, "--verify"), (opts.exists, "--exists")];
    let mut active = modes.into_iter().filter_map(|(set, name)| set.then_some(name));
    if let (Some(a), Some(b)) = (active.next(), active.next()) {
        return Err(Error::invalid(format!("options '{a}' and '{b}' cannot be used together")));
    }
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    if opts.exists {
        let [name] = opts.patterns.as_slice() else {
            return Err(Error::invalid("--exists requires exactly one reference"));
        };
        // Query legacy names using the same path-safety rules as repair, not creation.
        let raw = RefName::for_deletion(name).and_then(|n| refs.read(n));
        return Ok(match raw {
            Ok(Some(_)) => ExitStatus::Success,
            Ok(None) => {
                eprintln!("error: reference does not exist");
                ExitStatus::NoMatch
            }
            Err(e) => {
                eprintln!("error: failed to look up reference: {e}");
                ExitStatus::Failure
            }
        });
    }
    if let Some(prefix) = opts.exclude {
        if opts.verify {
            return Ok(ExitStatus::Usage);
        }
        return exclude(ctx, &*refs, prefix);
    }
    let objects = ctx.objects::<H>()?;
    let width = match opts.abbrev {
        None => usize::MAX,
        Some(0) => revision::minimum(&ctx.repo.config, &objects)?,
        Some(n) => n.max(4),
    };
    let mut printer = Printer { objects, out: ctx.out, opts, width, scratch: Vec::new(), found: false };
    if opts.verify {
        if opts.patterns.is_empty() {
            return Err(Error::invalid("--verify requires a reference"));
        }
        for &name in &opts.patterns {
            let reference = RefName::new(name).ok().filter(|n| n.is_root() || name.starts_with(b"refs/"));
            let resolved = reference.map(|n| refs.resolve(n)).transpose()?;
            if let Some((id, peel)) = resolved.and_then(|r| r.id.map(|id| (id, r.peel))) {
                printer.show(name, id, peel)?;
            } else if opts.quiet {
                return Ok(ExitStatus::Failure);
            } else {
                return Err(Error::invalid(format!("'{}' - not a valid ref", String::from_utf8_lossy(name))));
            }
        }
        return Ok(ExitStatus::Success);
    }
    if opts.head {
        let head = refs.resolve(RefName::new(b"HEAD")?)?;
        if let Some(id) = head.id {
            printer.show(b"HEAD", id, head.peel)?;
        }
    }
    let prefixes: &[&[u8]] = match (opts.branches, opts.tags) {
        (true, true) => &[b"refs/heads/", b"refs/tags/"],
        (true, false) => &[b"refs/heads/"],
        (false, true) => &[b"refs/tags/"],
        (false, false) => &[b"refs/"],
    };
    let mut ids = Vec::new();
    let mut present = Vec::new();
    for prefix in prefixes {
        ranges::ref_pages(&*refs, prefix, |page| {
            let matches = |name: &[u8]| {
                opts.patterns.is_empty()
                    || opts
                        .patterns
                        .iter()
                        .any(|&p| name.strip_suffix(p).is_some_and(|s| s.is_empty() || s.ends_with(b"/")))
            };
            let broken = page.broken().find(|name| matches(name));
            // Probe all packed tips against one catalog snapshot per page.
            // Recheck misses individually (including the implicit empty tree)
            // and report errors in output order, not in probe order.
            present.clear();
            if opts.patterns.is_empty() && !opts.dereference && page.rows().nth(1).is_some() {
                ids.clear();
                ids.extend(page.rows().take_while(|row| broken.is_none_or(|key| row.name < key)).map(|row| row.id));
                printer.objects.probe(&ids, &mut present)?;
            }
            let mut hits = present.iter();
            for row in page.rows() {
                if broken.is_some_and(|key| key <= row.name) {
                    break;
                }
                if hits.next() == Some(&true) {
                    printer.found = true;
                    if !opts.quiet {
                        printer.line(row.name, row.id, false)?;
                    }
                } else if matches(row.name) {
                    printer.show(row.name, row.id, row.peel)?;
                }
            }
            if let Some(name) = broken {
                return Err(bad_ref(name, Id::<H>::null()));
            }
            Ok(())
        })?;
    }
    Ok(if printer.found { ExitStatus::Success } else { ExitStatus::Failure })
}

fn bad_ref<H: HashKind>(name: &[u8], id: Id<H>) -> Error {
    Error::invalid(format!("git show-ref: bad ref {} ({id})", String::from_utf8_lossy(name)))
}

struct Printer<'a, H: HashKind> {
    objects: ObjectStore<H>,
    out: &'a mut dyn Write,
    opts: &'a Options<'a>,
    width: usize,
    scratch: Vec<u8>,
    found: bool,
}

impl<H: HashKind> Printer<'_, H> {
    fn show(&mut self, name: &[u8], id: Id<H>, peel: Peel<H>) -> Result<()> {
        self.found = true;
        // Like odb_has_object, listing only needs existence. Avoid opening
        // and inflating pack data unless peeling needs the actual type.
        let inspect = self.opts.dereference && !self.opts.quiet && matches!(peel, Peel::Unknown);
        let is_tag = if inspect {
            self.objects
                .header(&id)
                .map_err(|e| if matches!(e.reason(), fori_core::Reason::Missing(_)) { bad_ref(name, id) } else { e })?
                .0
                == fori_core::ObjectKind::Tag
        } else {
            if !self.objects.contains(&id)? {
                return Err(bad_ref(name, id));
            }
            false
        };
        if self.opts.quiet {
            return Ok(());
        }
        self.line(name, id, false)?;
        if self.opts.dereference {
            let target = match peel {
                Peel::Peeled(id) => id,
                Peel::Unknown if is_tag => {
                    fori_history::peel(&self.objects, id, fori_history::Peel::Tags, &mut self.scratch)?.0
                }
                _ => return Ok(()),
            };
            self.line(name, target, true)?;
        }
        Ok(())
    }

    fn line(&mut self, name: &[u8], id: Id<H>, peeled: bool) -> Result<()> {
        let hex = id.hex();
        let value = if self.width >= hex.as_bytes().len() {
            hex.as_bytes()
        } else {
            revision::abbreviated(&self.objects, id, &hex, self.width)?
        };
        self.out.write_all(value).map_err(output_error)?;
        if peeled || !self.opts.hash {
            self.out.write_all(b" ").and_then(|()| self.out.write_all(name)).map_err(output_error)?;
        }
        self.out.write_all(if peeled { b"^{}\n" } else { b"\n" }).map_err(output_error)
    }
}

fn exclude<H: HashKind>(ctx: &mut Context<'_>, refs: &dyn RefStore<H>, prefix: &[u8]) -> Result<ExitStatus> {
    let mut input = io::stdin().lock();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if input.read_until(b'\n', &mut buf).map_err(|e| Error::io("read", "stdin", e))? == 0 {
            break;
        }
        let line = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let line = line.strip_suffix(b"^{}").unwrap_or(line);
        let name = line.rsplit(u8::is_ascii_whitespace).next().unwrap_or_default();
        if !name.starts_with(prefix) {
            continue;
        }
        let Ok(reference) = RefName::qualified(name) else {
            eprintln!("warning: ref '{}' ignored", String::from_utf8_lossy(name));
            continue;
        };
        if !name.starts_with(b"refs/") || refs.resolve(reference)?.id.is_none() {
            ctx.line(line)?;
        }
    }
    Ok(ExitStatus::Success)
}
