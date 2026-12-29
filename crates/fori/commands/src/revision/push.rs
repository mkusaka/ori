//! Map a local branch to its destination, then map that remote name back
//! through the fetch refspec. The two mappings need not preserve names.
use super::missing;
use fori_core::{Error, Result};
use fori_repo::Config;

fn refspec(config: &Config, remote: &[u8], key: &[u8], source: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut configured = false;
    let mut found = None;
    for (_, name, value) in config.entries() {
        if name.strip_prefix(b"remote.").and_then(|s| s.strip_suffix(key)) != Some(remote) {
            continue;
        }
        configured = true;
        let spec = value.ok_or_else(missing)?;
        let spec = spec.strip_prefix(b"+").unwrap_or(spec);
        if spec.starts_with(b"^") {
            return Err(Error::unsupported("negative remote mapping"));
        }
        if found.is_some() {
            continue;
        }
        let mut parts = spec.splitn(2, |&b| b == b':');
        let from = parts.next().ok_or_else(missing)?;
        let to = parts.next().unwrap_or(from);
        if from == source || spec == b":" {
            found = Some(if to.is_empty() { source } else { to }.to_vec());
        } else if let Some(star) = from.iter().position(|&c| c == b'*') {
            let (before, after) = from.split_at(star);
            let Some(middle) = source.strip_prefix(before).and_then(|s| s.strip_suffix(after.strip_prefix(b"*")?))
            else {
                continue;
            };
            let mut target = to.splitn(2, |&c| c == b'*');
            found = Some([target.next().ok_or_else(missing)?, middle, target.next().ok_or_else(missing)?].concat());
        }
    }
    if configured && found.is_none() {
        return Err(missing());
    }
    Ok(found)
}

pub(crate) fn target(config: &Config, branch: &[u8]) -> Result<Vec<u8>> {
    destination(config, branch).map(|(_, name)| name)
}

pub(crate) fn destination<'a>(config: &'a Config, branch: &[u8]) -> Result<(&'a [u8], Vec<u8>)> {
    let setting = |suffix: &[u8]| {
        config.entries().rev().find_map(|(_, key, value)| {
            (key.strip_prefix(b"branch.")?.strip_suffix(suffix)? == branch).then_some(value).flatten()
        })
    };
    let fetch = setting(b".remote").unwrap_or(b"origin");
    let remote = setting(b".pushremote").or_else(|| config.get("remote.pushdefault")).unwrap_or(fetch);
    let local = [b"refs/heads/".as_slice(), branch].concat();
    let explicit = refspec(config, remote, b".push", &local)?;
    let dest = if let Some(dest) = explicit.as_deref() {
        dest
    } else {
        match config.get("push.default").unwrap_or(b"simple") {
            b"nothing" => return Err(missing()),
            b"upstream" | b"tracking" if remote == fetch => setting(b".merge").ok_or_else(missing)?,
            b"simple" if remote == fetch && setting(b".merge") != Some(local.as_slice()) => return Err(missing()),
            b"current" | b"matching" | b"simple" => &local,
            _ => return Err(missing()),
        }
    };
    if remote == b"." {
        return Ok((remote, dest.to_vec()));
    }
    // A URL may borrow a unique remote's tracking refspec, not its push policy.
    let tracking = crate::transfer::config::push_tracking(config, remote)?.unwrap_or(remote);
    Ok((remote, refspec(config, tracking, b".fetch", dest)?.ok_or_else(missing)?))
}
