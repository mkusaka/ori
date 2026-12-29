mod create;
mod header;
use crate::{Context, ExitStatus, Standalone, pack_objects, ranges};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_odb::ReceiveOptions;
use header::Header;
use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufRead, BufReader, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

pub(crate) struct Source {
    pub(crate) header: Header,
    pub(crate) pack: BufReader<File>,
}
impl Source {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let mut pack = BufReader::new(File::open(path).map_err(|e| Error::io("open bundle", path, e))?);
        let header = Header::read(&mut pack)?;
        Ok(Self { header, pack })
    }
}
fn read<T>(cwd: &Path, path: &OsStr, consume: impl FnOnce(Header, &mut dyn BufRead) -> Result<T>) -> Result<T> {
    if path == "-" {
        let mut input = io::stdin().lock();
        let header = Header::read(&mut input)?;
        consume(header, &mut input)
    } else {
        let mut source = Source::open(&cwd.join(path))?;
        consume(source.header, &mut source.pack)
    }
}
fn list(cwd: &Path, out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    let Some((file, names)) = args.split_first() else { return Ok(ExitStatus::Usage) };
    read(cwd, file, |header, _| header.list(out, names))
}
pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match args {
        [op, rest @ ..] if op == "list-heads" => list(&ctx.cwd, ctx.out, rest),
        _ => Err(Error::invalid("need a repository to use bundle")),
    }
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let Some((op, rest)) = args.split_first() else { return Ok(ExitStatus::Usage) };
    if op == "list-heads" {
        return list(&ctx.cwd, ctx.out, rest);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => command::<Sha1>(ctx, op, rest),
        Format::Sha256 => command::<Sha256>(ctx, op, rest),
    }
}
fn command<H: HashKind>(ctx: &mut Context<'_>, op: &OsStr, mut args: &[OsString]) -> Result<ExitStatus> {
    let mut quiet = false;
    let mut version = None;
    while let Some((arg, rest)) = args.split_first() {
        match arg.as_bytes() {
            b"-q" | b"--quiet" => quiet = true,
            b"--version=2" if op == "create" => version = Some(2),
            b"--version=3" if op == "create" => version = Some(3),
            b"--" => {
                args = rest;
                break;
            }
            [b'-', _, ..] => return Err(Error::unsupported("bundle option")),
            _ => break,
        }
        args = rest;
    }
    let Some((path, names)) = args.split_first() else { return Ok(ExitStatus::Usage) };
    if op == "create" {
        return create::run::<H>(ctx, path, names, version);
    }
    if op != "unbundle" && (op != "verify" || !names.is_empty()) {
        return Ok(ExitStatus::Usage);
    }
    let cwd = ctx.cwd.clone();
    read(&cwd, path, |header, pack| {
        if header.format != ctx.repo.layout.format {
            return Err(Error::invalid("bundle uses a different hash algorithm"));
        }
        let store = ctx.objects::<H>()?;
        if !header.prerequisites.is_empty() {
            let mut roots = Vec::new();
            let mut missing = false;
            for hex in &header.prerequisites {
                let id = Id::<H>::parse(hex)?;
                if !store.contains(&id)? {
                    if !quiet {
                        if !missing {
                            eprintln!("error: Repository lacks these prerequisite commits:");
                        }
                        eprintln!("error: {id} ");
                    }
                    missing = true;
                }
                roots.push(id);
            }
            if missing {
                return Ok(ExitStatus::Failure);
            }
            let mut history = ranges::history(ctx, &store)?;
            let ids = pack_objects::closure(&store, &mut history, &roots, &mut HashSet::new())?;
            let mut reader = store.reader();
            for id in ids {
                reader.header(&id)?;
            }
        }
        if op == "verify" {
            if !quiet {
                header.report(ctx.out)?;
                eprintln!("{} is okay", path.to_string_lossy());
            }
            return Ok(ExitStatus::Success);
        }
        let storage = ctx.storage()?;
        let options = ReceiveOptions {
            fix_thin: true,
            pipe: true,
            no_reverse_index: !storage.write_reverse_index,
            fsync_pack: storage.fsync_pack,
            fsync_index: storage.fsync_pack_metadata,
            ..Default::default()
        };
        store.receive_pack(pack, &options)?;
        header.list(ctx.out, names)
    })
}
