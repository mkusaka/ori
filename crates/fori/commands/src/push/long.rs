//! Resolve long names only after Flags has separated options from operands.
use fori_core::{Error, Result};
use std::os::unix::ffi::OsStrExt;

type Flag<'a> = (&'a [u8], Option<&'a [u8]>);

pub(super) fn resolve(arg: &[u8], plumbing: bool) -> Result<Option<Flag<'_>>> {
    if !arg.starts_with(b"--") || matches!(arg, b"--no-ipv4" | b"--no-ipv6") {
        return Ok(Some((arg, None)));
    }
    // Git handles help before prefix matching; never turn it into helper-status.
    if arg == b"--help" {
        return Ok(None);
    }
    let mut fields = arg.splitn(2, |b| *b == b'=');
    let key = fields.next().unwrap_or_default();
    let value = fields.next();
    // Unsupported Git options must still participate in ambiguity checks.
    let (table, reserved) = if plumbing {
        (include_str!("plumbing.options"), "--stateless-rpc --no-receive-pack --no-exec")
    } else {
        // Only a complete second no- prefix can negate Git's no-verify option.
        let extra = if key.starts_with(b"--no-no-") { "--no-no-verify" } else { "--ipv4 --ipv6" };
        (include_str!("../push.options"), extra)
    };
    let names = table.lines().filter_map(|line| line.split_once('|').map(|(flags, _)| flags));
    let mut found = None;
    let mut ambiguous = false;
    for flag in names.chain([reserved]).flat_map(str::split_ascii_whitespace) {
        let name = flag.split(['[', '=']).next().unwrap_or_default().as_bytes();
        if name.starts_with(key) {
            ambiguous = found.replace((name, flag.contains('='))).is_some();
            if key == name {
                ambiguous = false;
                break;
            }
        }
    }
    let Some((name, takes_value)) = found else { return Ok(None) };
    if key != name
        && let Some(v) = std::env::var_os("GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS")
        && fori_repo::config_boolean(Some(v.as_bytes()))?
    {
        return Err(Error::invalid(format!(
            "disallowed abbreviated or ambiguous option '{}'",
            String::from_utf8_lossy(&key[2..])
        )));
    }
    if ambiguous || value.is_some() && !takes_value {
        return Ok(None);
    }
    Ok(Some((if name == b"--no-no-verify" { b"--verify" } else { name }, value)))
}

#[test]
fn help_cannot_enable_send_pack_helper_status() -> Result<()> {
    assert_eq!(resolve(b"--help", true)?, None);
    assert_eq!(resolve(b"--helper-status", true)?, Some((b"--helper-status".as_slice(), None)));
    Ok(())
}
