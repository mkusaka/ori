//! Parse pull's own flags before any fetch or integration preflight. As in
//! parse_opt_passthru, keep each option and its value in one argument.
use crate::fetch::long::{self, Command::Pull, Flag};
use fori_core::{Error, Result};
use std::{
    ffi::OsString,
    os::unix::ffi::{OsStrExt, OsStringExt},
};

pub(super) struct Args {
    pub flags: Vec<OsString>,
    pub words: Vec<OsString>,
}

pub(super) fn split(args: &[OsString]) -> Result<Option<Args>> {
    let mut argv = args.iter().map(|s| s.as_bytes());
    let mut flags = Vec::new();
    let mut words = Vec::new();
    let mut cluster = b"".as_slice();
    loop {
        let flag = if let Some((&letter, tail)) = cluster.split_first() {
            cluster = tail;
            let name: &[u8] = match letter {
                b'v' => b"--verbose",
                b'q' => b"--quiet",
                b'r' => b"--rebase",
                b'n' => b"--no-stat",
                b's' => b"--strategy",
                b'X' => b"--strategy-option",
                b'a' => b"--append",
                b'f' => b"--force",
                b't' => b"--tags",
                b'p' => b"--prune",
                b'j' => b"--jobs",
                b'k' => b"--keep",
                b'o' => b"--server-option",
                b'4' => b"--ipv4",
                b'6' => b"--ipv6",
                b'S' => return Err(Error::unsupported("pull signing")),
                _ => {
                    eprintln!("error: unknown switch `{}'", char::from(letter));
                    return Ok(None);
                }
            };
            let value = match letter {
                b's' | b'X' | b'o' if tail.is_empty() => {
                    let Some(value) = argv.next() else {
                        eprintln!("error: switch `{}' requires a value", char::from(letter));
                        return Ok(None);
                    };
                    Some(value)
                }
                b's' | b'X' | b'o' | b'r' | b'j' if !tail.is_empty() => Some(std::mem::take(&mut cluster)),
                _ => None,
            };
            Flag { name, enabled: true, value }
        } else {
            let Some(arg) = argv.next() else { break };
            if matches!(arg, b"--" | b"--end-of-options") {
                words.extend(argv.map(|s| OsString::from_vec(s.to_vec())));
                break;
            }
            if !arg.starts_with(b"-") || arg == b"-" {
                words.push(OsString::from_vec(arg.to_vec()));
                continue;
            }
            let Some(raw) = arg.strip_prefix(b"--") else {
                cluster = &arg[1..];
                if long::short_typo(Pull, cluster) {
                    return Ok(None);
                }
                continue;
            };
            let Some(flag) = long::parse(Pull, raw, &mut argv, true)? else { return Ok(None) };
            flag
        };
        let mut arg = if flag.enabled { flag.name.to_vec() } else { [b"--no-".as_slice(), &flag.name[2..]].concat() };
        if let Some(value) = flag.value {
            arg.push(b'=');
            arg.extend_from_slice(value);
        }
        flags.push(OsString::from_vec(arg));
    }
    Ok(Some(Args { flags, words }))
}
