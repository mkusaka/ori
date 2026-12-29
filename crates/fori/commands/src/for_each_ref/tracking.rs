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
        let remote = config
            .entries()
            .rev()
            .find_map(|(_, key, value)| {
                let name = key.strip_prefix(b"branch.")?.strip_suffix(b".remote")?;
                (name == branch).then_some(value).flatten()
            })
            .unwrap_or(b"origin");
        let mut target = Vec::new();
        if remote == b"." {
            target.extend_from_slice(merge);
        } else {
            for (_, key, spec) in config.entries() {
                let Some(name) = key.strip_prefix(b"remote.").and_then(|k| k.strip_suffix(b".fetch")) else { continue };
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
    pub(super) fn upstream(&mut self, name: &[u8], tip: Id<H>, arg: &[u8], out: &mut Vec<u8>) -> Result<()> {
        let Some(branch) = name.strip_prefix(b"refs/heads/") else { return Ok(()) };
        let Some(t) = self.tracking.iter().find(|t| t.branch == branch) else { return Ok(()) };
        match arg {
            b"remotename" => out.extend_from_slice(t.remote),
            b"remoteref" => out.extend_from_slice(t.merge),
            _ if t.target.is_empty() => {}
            b"track" | b"track,nobracket" | b"trackshort" => {
                let short = arg == b"trackshort";
                let bracket = arg == b"track";
                let Some(upstream) =
                    self.refs.binary_search_by(|r| r.name.cmp(&t.target)).ok().and_then(|i| self.refs.get(i))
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
            _ => self.name(&t.target, arg, out)?,
        }
        Ok(())
    }
}
