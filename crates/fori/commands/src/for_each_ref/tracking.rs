use super::Reader;
use crate::output_error;
use fori_core::{Error, HashKind, Id, Result};
use fori_repo::Config;
use std::io::Write;

pub(crate) struct Tracking<'a> {
    pub branch: &'a [u8],
    remote: &'a [u8],
    pub(crate) merge: &'a [u8],
    pub(crate) target: Vec<u8>,
}

pub(crate) fn read(config: &Config) -> Result<Vec<Tracking<'_>>> {
    let mut records = Vec::new();
    for (_, key, merge) in config.entries() {
        let Some(branch) = key.strip_prefix(b"branch.").and_then(|b| b.strip_suffix(b".merge")) else { continue };
        let Some(merge) = merge else { continue };
        if records.iter().any(|t: &Tracking<'_>| t.branch == branch) {
            continue;
        }
        let remote = config.branch_values(branch, b".remote").flatten().next_back().unwrap_or(b"origin");
        let mut target = Vec::new();
        if remote == b"." {
            if !merge.starts_with(b"refs/") && merge != b"HEAD" && !merge.is_empty() {
                target.extend_from_slice(b"refs/heads/");
            }
            target.extend_from_slice(merge);
        } else {
            for (name, spec) in config.remote_fields(b".fetch") {
                if name != remote {
                    continue;
                }
                let Some(spec) = spec else { continue };
                let mut sides = spec.strip_prefix(b"+").unwrap_or(spec).splitn(2, |&b| b == b':');
                let Some(src) = sides.next() else { continue };
                if src.starts_with(b"^") {
                    return Err(Error::unsupported("negative remote fetch mapping"));
                }
                let Some(dst) = sides.next() else { continue };
                if src == merge {
                    target.extend_from_slice(dst);
                    break;
                }
                if let Some(prefix) = src.strip_suffix(b"*")
                    && let Some(rest) = merge.strip_prefix(prefix)
                    && let Some(to) = dst.strip_suffix(b"*")
                {
                    target.extend_from_slice(to);
                    target.extend_from_slice(rest);
                    break;
                }
            }
        }
        records.push(Tracking { branch, remote, merge, target });
    }
    Ok(records)
}

impl<H: HashKind> Reader<'_, H> {
    pub(super) fn tracking_field(
        &mut self,
        name: &[u8],
        tip: Id<H>,
        atom: super::Atom<'_>,
        out: &mut Vec<u8>,
    ) -> Result<()> {
        let Some(branch) = name.strip_prefix(b"refs/heads/") else { return Ok(()) };
        let arg = atom.arg;
        let pushed;
        let target = if atom.key == b"push" {
            if matches!(arg, b"remotename" | b"remoteref") {
                let setting = |key| self.config.branch_values(branch, key).flatten().next_back();
                let remote = setting(b".pushremote")
                    .or_else(|| self.config.get("remote.pushdefault"))
                    .or_else(|| setting(b".remote"));
                if arg == b"remotename" {
                    out.extend_from_slice(remote.unwrap_or_default());
                    return Ok(());
                }
                // A sole remote is implicit for refspec lookup, but not for remotename.
                let remote = remote.unwrap_or_else(|| {
                    let mut names = crate::transfer::config::ordered_names(self.config);
                    match (names.next(), names.next()) {
                        (Some(name), None) => name,
                        _ => b"origin",
                    }
                });
                for (key, value) in self.config.remote_fields(b".push") {
                    if key != remote {
                        continue;
                    }
                    let spec = value.ok_or_else(|| Error::invalid("missing push refspec"))?;
                    if spec.starts_with(b"^") {
                        return Err(Error::unsupported("negative push mapping"));
                    }
                    let spec = crate::transfer::refspec::Spec::fetch(spec)?;
                    let Some(dst) = spec.destination else { continue };
                    if !spec.matches(name) {
                        continue;
                    }
                    // Unlike fetch, this atom preserves a shorthand destination verbatim.
                    if spec.wildcard() {
                        let mut source = spec.source.split(|&b| b == b'*');
                        let capture = name
                            .strip_prefix(source.next().unwrap_or_default())
                            .and_then(|rest| rest.strip_suffix(source.next().unwrap_or_default()))
                            .ok_or_else(|| Error::invalid("invalid push mapping"))?;
                        let mut parts = dst.split(|&b| b == b'*');
                        out.extend_from_slice(parts.next().unwrap_or_default());
                        out.extend_from_slice(capture);
                        out.extend_from_slice(parts.next().unwrap_or_default());
                    } else {
                        out.extend_from_slice(dst);
                    }
                    break;
                }
                return Ok(());
            }
            pushed = match crate::revision::push::target(self.config, branch) {
                Ok(target) => target,
                Err(e) if matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "Needed a single revision") => {
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            &pushed
        } else {
            let Some(t) = self.tracking.iter().find(|t| t.branch == branch) else { return Ok(()) };
            match arg {
                b"remotename" => return self.name(t.remote, b"", out),
                b"remoteref" => return self.name(t.merge, b"", out),
                _ => &t.target,
            }
        };
        match arg {
            _ if target.is_empty() => {}
            b"track" | b"track,nobracket" | b"nobracket,track" | b"trackshort" => {
                let short = arg == b"trackshort";
                let bracket = arg == b"track";
                let Some(upstream) =
                    self.refs.binary_search_by(|r| r.name.cmp(target)).ok().and_then(|i| self.refs.get(i))
                else {
                    if !short {
                        out.extend_from_slice(if bracket { b"[gone]" } else { b"gone" });
                    }
                    return Ok(());
                };
                let history = self.history.as_mut().ok_or_else(|| Error::invalid("missing tracking walk"))?;
                let counts = history.ahead_behind(tip, upstream.id)?;
                let (a, b) = (counts.ahead, counts.behind);
                if short {
                    out.extend_from_slice(match (a, b) {
                        (0, 0) => b"=",
                        (0, _) => b"<",
                        (_, 0) => b">",
                        _ => b"<>",
                    });
                } else if a != 0 || b != 0 {
                    if bracket {
                        out.push(b'[');
                    }
                    if a != 0 {
                        write!(out, "ahead {a}").map_err(output_error)?;
                    }
                    if a != 0 && b != 0 {
                        out.extend_from_slice(b", ");
                    }
                    if b != 0 {
                        write!(out, "behind {b}").map_err(output_error)?;
                    }
                    if bracket {
                        out.push(b']');
                    }
                }
            }
            _ => self.name(target, arg, out)?,
        }
        Ok(())
    }
}
