//! Protocol v2 server options. Configured defaults are ignored on v0/v1;
//! an explicit request must never silently degrade to a legacy fetch.
use super::{
    refspec::{Mode, Spec},
    source::Peer,
};
use fori_core::{Error, HashKind, Id, Result};
use fori_net::session::Negotiated;
use fori_repo::Config;

/// Cover every spelling resolved by transfer::map::precedence, including
/// the remote's symbolic HEAD. Prefix matching is only an advertisement
/// optimization; selection and exclusions still run on the returned refs.
fn expand(peer: &mut Negotiated, source: &[u8]) -> std::io::Result<()> {
    peer.ref_prefix(source)?;
    for base in [b"refs/".as_slice(), b"refs/tags/", b"refs/heads/", b"refs/remotes/"] {
        peer.ref_prefix(&[base, source].concat())?;
    }
    peer.ref_prefix(&[b"refs/remotes/", source, b"/HEAD"].concat())
}

pub(crate) fn fetch_prefixes<H: HashKind>(
    peer: &mut Peer,
    explicit: &[Spec<'_>],
    configured: &[Spec<'_>],
    merge: &[&[u8]],
    tags: bool,
    follow_head: bool,
) -> std::io::Result<()> {
    let Peer::Wire(wire) = peer else { return Ok(()) };
    if !wire.is_v2() {
        return Ok(());
    }
    let specs = if explicit.is_empty() { configured } else { explicit };
    for spec in specs {
        if spec.mode == Mode::Exclude || Id::<H>::from_hex(spec.source).is_some() {
            continue;
        }
        if spec.wildcard() {
            wire.ref_prefix(spec.source.split(|&b| b == b'*').next().unwrap_or_default())?;
        } else {
            expand(wire, spec.source)?;
        }
    }
    if explicit.is_empty() {
        // branch.merge contributes a literal prefix, unlike a fetch refspec.
        // Expanding shorthand here can introduce a different merge candidate.
        for source in merge {
            wire.ref_prefix(source)?;
        }
        if configured.is_empty() && merge.is_empty() {
            wire.ref_prefix(b"HEAD")?;
        }
    }
    if tags {
        wire.ref_prefix(b"refs/tags/")?;
    }
    if follow_head {
        wire.ref_prefix(b"HEAD")?;
    }
    Ok(())
}

pub(crate) fn clone_prefixes(
    peer: &mut Peer,
    branch: Option<&[u8]>,
    tags: bool,
    mirror: bool,
    single: bool,
) -> std::io::Result<()> {
    let Peer::Wire(wire) = peer else { return Ok(()) };
    if !wire.is_v2() {
        return Ok(());
    }
    wire.ref_prefix(if mirror { b"refs/" } else { b"refs/heads/" })?;
    if tags || branch.is_some() {
        wire.ref_prefix(b"refs/tags/")?;
    }
    if let Some(name) = branch {
        expand(wire, name)?;
        if single {
            return Ok(());
        }
    }
    wire.ref_prefix(b"HEAD")
}

pub(crate) struct Options<'a> {
    values: Vec<&'a [u8]>,
    explicit: bool,
}

impl<'a> Options<'a> {
    pub(crate) fn select(config: &'a Config, name: &[u8], args: &'a [Vec<u8>]) -> Result<Self> {
        let mut values = Vec::new();
        for (source, key, value) in config.entries() {
            let Some(remote) = key.strip_prefix(b"remote.").and_then(|k| k.strip_suffix(b".serveroption")) else {
                continue;
            };
            let Some(value) = value else {
                let key = String::from_utf8_lossy(key);
                eprintln!("error: missing value for '{key}'");
                let origin = if source.scope == fori_repo::Scope::Command { "command-line config" } else { "config" };
                return Err(Error::invalid(format!("unable to parse '{key}' from {origin}")));
            };
            if remote == name && args.is_empty() {
                if value.is_empty() {
                    values.clear();
                } else {
                    values.push(value);
                }
            }
        }
        values.extend(args.iter().map(Vec::as_slice));
        Ok(Self { values, explicit: !args.is_empty() })
    }

    pub(crate) fn empty(&self) -> bool {
        self.values.is_empty()
    }

    pub(crate) fn apply(&self, mut peer: Peer) -> Result<Peer> {
        if !self.empty() && matches!(peer, Peer::Helper(_)) {
            return Err(Error::unsupported("server options with batch helper"));
        }
        if !self.empty()
            && let Peer::Wire(wire) = &mut peer
        {
            if wire.is_v2() {
                wire.server_options(&self.values).map_err(super::transport_error)?;
            } else if self.explicit {
                eprintln!("hint: see protocol.version in 'git help config' for more details");
                return Err(Error::invalid("server options require protocol version 2 or later"));
            }
        }
        Ok(peer)
    }
}
