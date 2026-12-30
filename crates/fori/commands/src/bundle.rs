mod create;
mod header;
use crate::{Context, ExitStatus, Standalone, pack_objects, ranges};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_history::{History, Overrides};
use fori_odb::{ObjectStore, ReceiveOptions};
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
    pub(crate) helper_head: Option<Vec<u8>>,
    pub(crate) helper_refspecs: Vec<Vec<u8>>,
    pub(crate) header: Header,
    pub(crate) pack: BufReader<File>,
}
impl Source {
    /// A missing prerequisite has already been reported when this returns false.
    pub(crate) fn verify_prerequisites<H: HashKind>(&self, store: &ObjectStore<H>, common_dir: &Path) -> Result<bool> {
        if self.header.format != H::FORMAT {
            return Err(Error::invalid("bundle uses a different hash algorithm"));
        }
        if self.header.prerequisites.is_empty() {
            return Ok(true);
        }
        let mut overrides = Overrides::default();
        overrides.read_shallow(&ranges::optional(&common_dir.join("shallow"))?)?;
        let mut history = History::new(store, overrides);
        connected(&self.header, store, &mut history, false)
    }
    pub(crate) fn open(path: &Path) -> Result<Self> {
        Self::read(path)?.unfiltered()
    }
    /// The resource reader has already consumed a bounded header. Keep its
    /// buffered pack bytes and never resolve the source pathname again.
    pub(crate) fn from_resource(mut bytes: &[u8], pack: BufReader<File>) -> Result<Self> {
        let header = Header::read(&mut bytes)?;
        Self { helper_head: None, helper_refspecs: Vec::new(), header, pack }.unfiltered()
    }
    fn unfiltered(self) -> Result<Self> {
        if self.header.filter.is_some() {
            return Err(Error::invalid("cannot clone from filtered bundle"));
        }
        Ok(self)
    }
    fn read(path: &Path) -> Result<Self> {
        let mut pack = BufReader::new(File::open(path).map_err(|e| Error::io("open bundle", path, e))?);
        let header = Header::read(&mut pack)?;
        Ok(Self { helper_head: None, helper_refspecs: Vec::new(), header, pack })
    }
}
fn connected<H: HashKind>(
    header: &Header,
    store: &ObjectStore<H>,
    history: &mut History<'_, H>,
    quiet: bool,
) -> Result<bool> {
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
        return Ok(false);
    }
    // A prerequisite commit without its referenced trees and blobs is
    // not enough to receive an incremental bundle into a complete store.
    let checked = pack_objects::closure(store, history, &roots, &mut HashSet::new()).and_then(|ids| {
        let mut reader = store.reader();
        for id in ids {
            reader.header(&id)?;
        }
        Ok(())
    });
    match checked {
        Ok(()) => Ok(true),
        Err(error) if matches!(error.reason(), fori_core::Reason::Missing(_)) => {
            if !quiet {
                eprintln!(
                    "error: some prerequisite commits exist in the object store, but are not connected to the repository's history"
                );
            }
            Ok(false)
        }
        Err(error) => Err(error),
    }
}
fn read<T>(cwd: &Path, path: &OsStr, consume: impl FnOnce(Header, &mut dyn BufRead) -> Result<T>) -> Result<T> {
    if path == "-" {
        let mut input = io::stdin().lock();
        let header = Header::read(&mut input)?;
        consume(header, &mut input)
    } else {
        let mut source = Source::read(&cwd.join(path))?;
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
        [op, ..] if op == "unbundle" => Err(Error::invalid("Need a repository to unbundle.")),
        [op, ..] if op == "create" => Err(Error::invalid("Need a repository to create a bundle.")),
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
    let mut progress = None;
    while let Some((arg, rest)) = args.split_first() {
        match arg.as_bytes() {
            b"-q" | b"--quiet" => quiet = true,
            b"--progress" if op == "create" => progress = Some(true),
            b"--no-progress" if op == "create" => progress = Some(false),
            b"--no-quiet" if op == "create" => {
                quiet = false;
                progress = Some(true);
            }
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
        use std::io::IsTerminal;
        let progress = !quiet && progress.unwrap_or_else(|| std::io::stderr().is_terminal());
        return create::run::<H>(ctx, path, names, version, progress);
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
        if !header.prerequisites.is_empty() && !connected(&header, &store, &mut ranges::history(ctx, &store)?, quiet)? {
            return Ok(ExitStatus::Failure);
        }
        if op == "verify" {
            if !quiet {
                header.report(ctx.out)?;
                let label = if path == "-" { "<stdin>".into() } else { path.to_string_lossy() };
                eprintln!("{label} is okay");
            }
            return Ok(ExitStatus::Success);
        }
        let filter = header.filter.as_deref().map(fori_net::protocol::BlobFilter::parse).transpose()?;
        let tips = header.refs.iter().map(|(_, hex)| Id::<H>::parse(hex)).collect::<Result<Vec<_>>>()?;
        let storage = ctx.storage()?;
        let options = ReceiveOptions {
            promisor: header.filter.as_ref().map(|_| b"from-bundle\n".to_vec()),
            fix_thin: true,
            pipe: true,
            no_reverse_index: !storage.write_reverse_index,
            fsync_method: storage.fsync_method,
            fsync_pack: storage.fsync_pack,
            fsync_index: storage.fsync_pack_metadata,
            ..Default::default()
        };
        let incoming = store.receive(pack, &options)?;
        let verified = if filter.is_some_and(|f| f.omits_trees()) {
            incoming.verify_tips(&mut crate::transfer::receive::TreePromises(&mut &store), &tips)?
        } else {
            incoming.verify_tips(&mut &store, &tips)?
        };
        verified.install()?;
        header.list(ctx.out, names)
    })
}
