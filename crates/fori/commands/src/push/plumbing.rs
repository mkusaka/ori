//! Options and destination checks specific to send-pack, not push.
use super::{Options, config, transfer};
use fori_core::{Error, Result};
use fori_repo::{Config, Layout};

pub(super) fn option<'a>(opts: &mut Options<'a>, arg: &'a [u8], args: &mut crate::options::Flags<'a>) -> Result<bool> {
    match arg {
        b"--remote" => {
            let Some(value) = args.value() else { return Ok(false) };
            opts.tracking_remote = Some(value);
        }
        _ if let Some(value) = arg.strip_prefix(b"--remote=") => opts.tracking_remote = Some(value),
        b"--no-remote" => opts.tracking_remote = None,
        b"--helper-status" | b"--no-helper-status" => opts.helper_status = arg == b"--helper-status",
        b"--stdin" | b"--no-stdin" => opts.stdin = arg == b"--stdin",
        b"--stateless-rpc" => return Err(Error::unsupported("stateless send-pack")),
        _ => return Ok(false),
    }
    Ok(true)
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
    if remote.url != dest && !config::urls(config, name, false, false)?.iter().any(|url| url == dest) {
        return Err(Error::invalid(format!(
            "Destination {} is not a uri for {}",
            String::from_utf8_lossy(&transfer::anonymize(dest)),
            String::from_utf8_lossy(&transfer::anonymize(name))
        )));
    }
    Ok(remote)
}
