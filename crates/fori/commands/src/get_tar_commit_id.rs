use crate::{Context, ExitStatus, Standalone, output_error};
use fori_core::{Error, Result};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
};

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    extract(ctx.out, args)
}
pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    extract(ctx.out, args)
}
fn extract(out: &mut dyn Write, args: &[OsString]) -> Result<ExitStatus> {
    if !args.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    let mut buf = [0; 1024];
    io::stdin().lock().read_exact(&mut buf).map_err(|e| Error::io("read tar header", "stdin", e))?;
    let Some(id) = comment(&buf) else {
        return Ok(ExitStatus::Failure);
    };
    out.write_all(id).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
fn comment(buf: &[u8]) -> Option<&[u8]> {
    if buf.get(156) != Some(&b'g') {
        return None;
    }
    let record = buf.get(512..)?;
    let start = record.iter().position(|&b| b == b' ')?;
    let size = std::str::from_utf8(record.get(..start)?).ok()?.parse::<usize>().ok()?;
    let payload = record.get(start..size)?.strip_prefix(b" comment=")?;
    matches!(payload.len(), 41 | 65).then_some(payload)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn damaged_records() {
        let mut buf = [0; 1024];
        buf[156] = b'g';
        buf[512..523].copy_from_slice(b"52 comment=");
        assert_eq!(comment(&buf).map(<[u8]>::len), Some(41));
        for n in 0..4096 {
            let mut copy = buf;
            copy[512 + n % 512] ^= (n / 16) as u8;
            let _ = comment(&copy[..n % 1025]);
        }
    }
}
