//! Unlike a pack reader, show-index stops at the end of the offset table.
//! It does not need either checksum or a corresponding pack on disk.
use crate::{Context, ExitStatus, Standalone, output_error};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(ctx.out, args, Some(ctx.repo.layout.format))
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    dispatch(ctx.out, args, None)
}

fn dispatch(out: &mut dyn Write, args: &[OsString], mut format: Option<Format>) -> Result<ExitStatus> {
    let mut args = args.iter().map(|s| s.as_bytes());
    while let Some(arg) = args.next() {
        let name = match arg {
            b"--" => break,
            b"--object-format" => args.next(),
            _ if arg.starts_with(b"--object-format=") => arg.strip_prefix(b"--object-format="),
            _ if arg.starts_with(b"-") => return Ok(ExitStatus::Usage),
            _ => continue,
        };
        let Some(name) = name else { return Ok(ExitStatus::Usage) };
        format = Some(Format::from_name(name).ok_or_else(|| Error::invalid("Unknown hash algorithm"))?);
    }
    let mut input = io::stdin().lock();
    if format.is_none() {
        let _ = writeln!(io::stderr(), "warning: assuming SHA-1; use --object-format to override");
    }
    match format.unwrap_or(Format::Sha1) {
        Format::Sha1 => show::<Sha1>(&mut input, out)?,
        Format::Sha256 => show::<Sha256>(&mut input, out)?,
    }
    Ok(ExitStatus::Success)
}

fn bytes<const N: usize>(input: &mut impl Read) -> Result<[u8; N]> {
    let mut buf = [0; N];
    input.read_exact(&mut buf).map_err(|e| Error::io("read pack index", "stdin", e))?;
    Ok(buf)
}

fn word(input: &mut impl Read) -> Result<u32> {
    bytes(input).map(u32::from_be_bytes)
}

fn oid<H: HashKind>(input: &mut impl Read) -> Result<Id<H>> {
    let mut buf = H::Bytes::default();
    input.read_exact(buf.as_mut()).map_err(|e| Error::io("read object ID", "stdin", e))?;
    Id::from_bytes(buf.as_ref()).ok_or_else(|| Error::corrupt("invalid object ID"))
}

fn show<H: HashKind>(input: &mut impl Read, out: &mut dyn Write) -> Result<()> {
    let first = word(input)?;
    let v2 = first == 0xff744f63;
    if v2 && word(input)? != 2 {
        return Err(Error::invalid("unknown index version"));
    }
    let mut count = if v2 { 0 } else { first };
    for _ in usize::from(!v2)..256 {
        let next = word(input)?;
        if next < count {
            return Err(Error::corrupt("pack index fanout"));
        }
        count = next;
    }
    if !v2 {
        for _ in 0..count {
            let offset = word(input)?;
            let id = oid::<H>(input)?;
            writeln!(out, "{offset} {id}").map_err(output_error)?;
        }
        return Ok(());
    }
    // The fanout alone must not cause an allocation. Grow only for IDs actually read.
    let mut rows = Vec::new();
    for _ in 0..count {
        let id = oid::<H>(input)?;
        rows.try_reserve(1).map_err(|_| Error::invalid("pack index too large"))?;
        rows.push((id, 0, 0));
    }
    for (_, crc, _) in &mut rows {
        *crc = word(input)?;
    }
    for (_, _, offset) in &mut rows {
        *offset = word(input)?;
    }
    let mut slot = 0u32;
    for (id, crc, raw) in rows {
        let offset = if raw < 0x8000_0000 {
            u64::from(raw)
        } else {
            if raw & 0x7fff_ffff != slot {
                return Err(Error::corrupt("inconsistent 64b offset index"));
            }
            let bytes = bytes(input).map_err(|_| Error::invalid(format!("unable to read 64b offset {slot}")))?;
            slot = slot.checked_add(1).ok_or_else(|| Error::corrupt("offset table overflow"))?;
            u64::from_be_bytes(bytes)
        };
        writeln!(out, "{offset} {id} ({crc:08x})").map_err(output_error)?;
    }
    Ok(())
}

#[test]
fn short_index_with_maximum_fanout() {
    let mut input = b"\xfftOc\0\0\0\x02".to_vec();
    input.extend([0xff; 1024]);
    let mut out = Vec::new();
    assert!(show::<Sha256>(&mut input.as_slice(), &mut out).is_err());
    assert!(out.is_empty());
}
