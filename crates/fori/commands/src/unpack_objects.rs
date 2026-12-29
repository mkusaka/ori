use crate::{Context, ExitStatus, output_error};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_odb::{ObjectStore, ReceiveOptions};
use std::ffi::OsString;
use std::io::{self, Read};
use std::os::unix::ffi::OsStrExt;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    run_with_boundary(ctx, args, None)
}

pub(super) fn run_with_boundary(
    ctx: &mut Context<'_>,
    args: &[OsString],
    shallow: Option<&std::path::Path>,
) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => unpack::<Sha1>(ctx, args, shallow),
        Format::Sha256 => unpack::<Sha256>(ctx, args, shallow),
    }
    .map_err(|e| match e.reason() {
        fori_core::Reason::Io { action: "receive pack", source, .. }
            if source.kind() == io::ErrorKind::UnexpectedEof =>
        {
            Error::invalid("early EOF")
        }
        _ => e,
    })
}

fn unpack<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    shallow: Option<&std::path::Path>,
) -> Result<ExitStatus> {
    let mut opts = ReceiveOptions { pipe: true, fix_thin: true, ..Default::default() };
    opts.fsck.modules = Some(crate::index_pack::modules);
    let mut dry_run = false;
    let mut header = Vec::new();
    let mut limit = 0;
    for arg in args {
        let arg = arg.as_bytes();
        match arg {
            b"-q" => (),
            b"-n" => dry_run = true,
            b"-r" => return Err(Error::unsupported("unpack-objects recovery mode")),
            b"--strict" => opts.strict = true,
            _ if arg.starts_with(b"--strict=") => {
                opts.strict = true;
                for setting in arg
                    .strip_prefix(b"--strict=")
                    .unwrap_or_default()
                    .split(|b| matches!(b, b',' | b' ' | b'|'))
                    .filter(|s| !s.is_empty())
                {
                    let mut pair = setting.splitn(2, |b| matches!(b, b'=' | b':'));
                    let key = pair.next().unwrap_or_default();
                    let value = pair.next().ok_or_else(|| Error::invalid("invalid fsck option"))?;
                    opts.fsck.setting::<H>(key, value, &ctx.cwd)?;
                }
            }
            _ if let Some(raw) = arg.strip_prefix(b"--pack_header=") => header = crate::index_pack::pack_header(raw)?,
            _ if arg.starts_with(b"--max-input-size=") => {
                limit = arg
                    .strip_prefix(b"--max-input-size=")
                    .and_then(|v| std::str::from_utf8(v).ok())
                    .and_then(|v| v.parse::<u64>().ok())
                    .ok_or_else(|| Error::invalid("invalid input size"))?;
            }
            _ => return Ok(ExitStatus::Usage),
        }
    }
    let input = header.as_slice().chain(io::stdin().lock()).take(if limit == 0 { u64::MAX } else { limit });
    let tail = if dry_run {
        ObjectStore::<H>::check_pack_stream(input)?
    } else {
        let store = ctx.objects::<H>()?;
        // receive-pack supplies a temporary boundary. Never publish it here:
        // only the receiver knows which reference updates it accepted.
        let verified = if let Some(file) = shallow {
            let boundary = crate::transfer::shallow::Boundary::<H>::from_file(ctx.cwd.join(file), None)?;
            store.receive(input, &opts)?.verify(&mut boundary.links(&store))?
        } else {
            store.receive(input, &opts)?.verify(&mut &store)?
        };
        verified.install_loose()?
    };
    ctx.out.write_all(&tail).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
