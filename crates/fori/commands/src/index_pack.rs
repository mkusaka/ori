use crate::{Context, ExitStatus, output_error};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_odb::ReceiveOptions;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;

fn durability(value: Option<&[u8]>) -> Result<(bool, bool)> {
    let Some(value) = value else { return Ok((true, true)) };
    let mut defaults = 3;
    let mut add = 0;
    let mut remove = 0;
    for token in value.split(|b| *b == b',').map(<[u8]>::trim_ascii) {
        let (negative, component) = match token.strip_prefix(b"-") {
            Some(c) => (true, c),
            None => (false, token),
        };
        // Git matches component prefixes, so `pack` also selects `pack-metadata`.
        let mask = match component {
            b"none" if !negative => {
                defaults = 0;
                continue;
            }
            b"pack" | b"all" => 3,
            b"objects" | b"committed" | b"added" => 1,
            b"pack-metadata" | b"derived-metadata" => 2,
            b"loose-object" | b"commit-graph" | b"index" | b"reference" => 0,
            _ => return Err(Error::unsupported("core.fsync component")),
        };
        if negative {
            remove |= mask;
        } else {
            add |= mask;
        }
    }
    let bits = (defaults & !remove) | add;
    Ok((bits & 1 != 0, bits & 2 != 0))
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let config = &ctx.repo.config;
    if config.get("core.fsyncmethod").is_some_and(|v| !v.eq_ignore_ascii_case(b"fsync")) {
        return Err(Error::unsupported("core.fsyncMethod"));
    }
    let (fsync_pack, fsync_index) = durability(config.get("core.fsync"))?;
    let compression = config.integer("core.loosecompression", config.integer("core.compression", 1)?)?;
    let mut opts = ReceiveOptions {
        fsync_pack,
        fsync_index,
        compression: Some(i32::try_from(compression).map_err(|_| Error::invalid("invalid compression"))?),
        no_reverse_index: !ctx.repo.config.boolean("pack.writereverseindex", true)?,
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
            b"--keep" => opts.keep = Some(Vec::new()),
            b"--rev-index" => opts.no_reverse_index = false,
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
    if !stdin && (opts.pack_path.is_none() || opts.fix_thin) {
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
    let result = if stdin {
        opts.pipe = std::fs::metadata("/dev/stdin").is_ok_and(|m| m.file_type().is_fifo() || m.file_type().is_socket());
        store.receive_pack(io::stdin().lock(), &opts)?
    } else {
        let path = opts.pack_path.as_ref().ok_or_else(|| Error::invalid("missing pack path"))?;
        let file = File::open(path).map_err(|e| Error::io("open", path, e))?;
        store.receive_pack(file, &opts)?
    };
    if stdin {
        ctx.out.write_all(if result.kept { b"keep\t" } else { b"pack\t" }).map_err(output_error)?;
    }
    ctx.line(result.checksum.hex().as_str().as_bytes())?;
    ctx.out.write_all(&result.tail).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
