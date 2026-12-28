use crate::{Context, ExitStatus, output_error};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_odb::ReceiveOptions;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let storage = ctx.storage()?;
    let mut opts = ReceiveOptions {
        fsync_pack: storage.fsync_pack,
        fsync_index: storage.fsync_pack_metadata,
        compression: Some(storage.loose_compression),
        workers: storage.pack_threads,
        no_reverse_index: !storage.write_reverse_index,
        index_v1: match ctx.repo.config.integer("pack.indexversion", 2)? {
            0 | 1 => true,
            2 => false,
            _ => return Err(Error::invalid("invalid pack.indexVersion")),
        },
        ..Default::default()
    };
    let mut stdin = false;
    let mut format = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let bytes = arg.as_bytes();
        match bytes {
            b"--stdin" => stdin = true,
            b"--fix-thin" => opts.fix_thin = true,
            b"--strict" => opts.strict = true,
            _ if bytes.starts_with(b"--strict=") => {
                opts.strict = true;
                let settings = std::str::from_utf8(&bytes[9..]).map_err(|_| Error::invalid("invalid fsck options"))?;
                for setting in settings.split([',', ' ']).filter(|s| !s.is_empty()) {
                    let (name, level) = setting.split_once('=').ok_or_else(|| Error::invalid("invalid fsck option"))?;
                    opts.fsck.set(name, level)?;
                }
            }
            b"--keep" => opts.keep = Some(Vec::new()),
            b"--rev-index" => opts.no_reverse_index = false,
            b"--index-version=1" => opts.index_v1 = true,
            b"--index-version=2" => opts.index_v1 = false,
            b"--no-rev-index" => opts.no_reverse_index = true,
            b"-o" => opts.output = Some(ctx.cwd.join(args.next().ok_or_else(|| Error::invalid("missing index path"))?)),
            _ if bytes.starts_with(b"--keep=") => opts.keep = Some(bytes[7..].to_vec()),
            _ if bytes.starts_with(b"--object-format=") => {
                format = Some(Format::from_name(&bytes[16..]).ok_or_else(|| Error::invalid("unknown object format"))?)
            }
            _ if bytes.starts_with(b"--threads=") => {
                let n = crate::revision::number(&bytes[10..])?;
                opts.workers = (n != 0).then_some(n);
            }
            _ if bytes.starts_with(b"-") => return Err(Error::unsupported("index-pack option")),
            _ if opts.pack_path.is_none() => opts.pack_path = Some(ctx.cwd.join(OsStr::from_bytes(bytes))),
            _ => return Ok(ExitStatus::Usage),
        }
    }
    if !stdin && opts.fix_thin {
        return Err(Error::invalid("--fix-thin requires --stdin"));
    }
    if !opts.no_reverse_index && opts.output.as_ref().is_some_and(|path| path.extension().is_none_or(|e| e != "idx")) {
        return Err(Error::invalid("index file name must end with .idx"));
    }
    if !stdin && opts.pack_path.is_none() {
        return Ok(ExitStatus::Usage);
    }
    if stdin && format.is_some() {
        return Err(Error::invalid("--object-format cannot be used with --stdin"));
    }
    if opts.output.is_none() && opts.pack_path.as_ref().is_some_and(|p| p.extension().is_none_or(|e| e != "pack")) {
        return Err(Error::invalid("packfile name must end with .pack"));
    }
    match format.unwrap_or(ctx.repo.layout.format) {
        Format::Sha1 => receive::<Sha1>(ctx, opts, stdin),
        Format::Sha256 => receive::<Sha256>(ctx, opts, stdin),
    }
}
fn receive<H: HashKind>(ctx: &mut Context<'_>, mut opts: ReceiveOptions, stdin: bool) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let received = if stdin {
        opts.pipe = std::fs::metadata("/dev/stdin").is_ok_and(|m| m.file_type().is_fifo() || m.file_type().is_socket());
        store.receive(io::stdin().lock(), &opts)?
    } else {
        store.receive_file(&opts)?
    };
    let verified = if opts.strict {
        received.verify(&mut fori_history::History::new(&store, Default::default()))?
    } else {
        received.verify(&mut &store)?
    };
    let result = verified.install()?;
    if let Some(guard) = result.guard {
        guard.persist();
    }
    if stdin {
        ctx.out.write_all(if result.kept { b"keep\t" } else { b"pack\t" }).map_err(output_error)?;
    }
    ctx.line(result.checksum.hex().as_str().as_bytes())?;
    ctx.out.write_all(&result.tail).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
