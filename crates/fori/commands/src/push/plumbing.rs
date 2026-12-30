//! Options and destination checks specific to send-pack, not push.
use super::{Options, config, transfer};
use fori_core::{Error, Result};
use fori_repo::{Config, Layout};

pub(super) fn option<'a>(
    opts: &mut Options<'a, impl fori_core::HashKind>,
    arg: &[u8],
    value: impl FnOnce() -> Option<&'a [u8]>,
) -> bool {
    match arg {
        b"--remote" => {
            let Some(value) = value() else { return false };
            opts.tracking_remote = Some(value);
        }
        b"--no-remote" => opts.tracking_remote = None,
        b"--helper-status" | b"--no-helper-status" => opts.helper_status = arg == b"--helper-status",
        b"--stdin" | b"--no-stdin" => opts.stdin = arg == b"--stdin",
        b"--stateless-rpc" | b"--no-stateless-rpc" => opts.stateless = arg == b"--stateless-rpc",
        _ => return false,
    }
    true
}

pub(super) fn spec_line(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r\n").or_else(|| line.strip_suffix(b"\n")).unwrap_or(line)
}

// Reject a complete bad record without waiting for its producer to close the pipe.
// Keep the bytes together so refspecs borrow one buffer after the last append.
pub(super) fn read_specs<H: fori_core::HashKind>(input: impl std::io::BufRead, limit: u64) -> Result<Vec<u8>> {
    use std::io::BufRead;
    let mut input = input.take(limit + 1);
    let mut lines = Vec::new();
    loop {
        let start = lines.len();
        if input.read_until(b'\n', &mut lines).map_err(|e| Error::io("read", "stdin", e))? == 0 {
            return Ok(lines);
        }
        if input.limit() == 0 {
            return Err(Error::invalid("send-pack input too large"));
        }
        let spec = spec_line(&lines[start..]);
        // Explicit sources can be revision expressions, not necessarily ref names.
        if spec.contains(&0) {
            return Err(transfer::refspec::invalid(spec));
        }
        super::validate::<H>(spec)?;
    }
}

#[test]
fn stdin_stops_at_the_first_invalid_record() -> Result<()> {
    use fori_core::Sha1;
    use std::io::Cursor;
    let prefix = b"main\r\ninvalid..ref\n";
    let mut input = Cursor::new(b"main\r\ninvalid..ref\ntrailing\n");
    assert!(read_specs::<Sha1>(&mut input, 64).is_err());
    assert_eq!(input.position(), prefix.len() as u64);
    let data = b"main\r\nnext";
    let limit = data.len() as u64;
    assert_eq!(read_specs::<Sha1>(&data[..], limit)?, data);
    assert!(read_specs::<Sha1>(&data[..], limit - 1).is_err());
    assert!(read_specs::<Sha1>(&b"main\r\nnext\n"[..], limit).is_err());
    assert!(read_specs::<Sha1>(&b"main\0:refs/heads/new\n"[..], 64).is_err());
    Ok(())
}

/// The name authorizes tracking via a fetch URL, never redirection to a push URL.
pub(super) fn destination<'a>(
    config: &'a Config,
    layout: &Layout,
    dest: &'a [u8],
    name: Option<&'a [u8]>,
) -> Result<config::Remote<'a>> {
    let Some(name) = name else { return Ok(config::Remote::new(dest, dest.to_vec())) };
    let remote = config::remote_for_head(config, Some((layout, b"")), Some(name))?
        .ok_or_else(|| Error::invalid("missing remote"))?;
    if !remote.has_fetch_url(config, dest)? {
        return Err(Error::invalid(format!(
            "Destination {} is not a uri for {}",
            String::from_utf8_lossy(&transfer::anonymize(dest)),
            String::from_utf8_lossy(&transfer::anonymize(name))
        )));
    }
    Ok(remote)
}
