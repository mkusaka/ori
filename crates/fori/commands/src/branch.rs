//! A bare name without --list goes to the branch mutation driver.
mod change;
use crate::{Context, ExitStatus, for_each_ref, revision};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_refs::{RefName, RefStore};
use fori_repo::Pattern;
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Default, Clone, Copy, PartialEq)]
enum Scope {
    #[default]
    Local,
    Remote,
    Both,
}

#[derive(Default)]
pub(crate) struct List {
    scope: Scope,
    patterns: Vec<Pattern>,
    verbose: u8,
    custom: bool,
}

impl List {
    pub(crate) fn accepts(&self, name: &[u8]) -> bool {
        let short = if let Some(branch) = name.strip_prefix(b"refs/heads/") {
            if self.scope == Scope::Remote {
                return false;
            }
            branch
        } else if let Some(remote) = name.strip_prefix(b"refs/remotes/") {
            if self.scope == Scope::Local {
                return false;
            }
            remote
        } else if name == b"HEAD" && self.scope != Scope::Remote {
            name
        } else {
            return false;
        };
        self.patterns.is_empty() || self.patterns.iter().any(|p| p.matches(short))
    }

    pub(crate) fn template(&self) -> Option<&'static [u8]> {
        if self.custom {
            return None;
        }
        Some(match self.verbose {
            0=>b"",
            1=>b"%(objectname:short) %(if)%(upstream:track)%(then)%(upstream:track) %(end)%(subject)",
            _=>b"%(objectname:short) %(if)%(upstream)%(then)[%(upstream:short)%(if)%(upstream:track)%(then): %(upstream:track,nobracket)%(end)] %(end)%(subject)",
        })
    }

    fn display<'a>(&self, name: &'a [u8]) -> &'a [u8] {
        if let Some(short) = name.strip_prefix(b"refs/heads/") {
            return short;
        }
        let prefix = if self.scope == Scope::Both { b"refs/".as_slice() } else { b"refs/remotes/" };
        name.strip_prefix(prefix).unwrap_or(name)
    }

    pub(crate) fn width(&self, name: &[u8]) -> usize {
        if self.verbose == 0 || self.custom {
            return 0;
        }
        let bytes = self.display(name);
        std::str::from_utf8(bytes).map_or(bytes.len(), |s| s.chars().count())
    }

    pub(crate) fn prefix(&self, name: &[u8], symref: &[u8], current: bool, width: usize, out: &mut Vec<u8>) -> bool {
        if self.custom {
            return true;
        }
        out.extend_from_slice(if current { b"* " } else { b"  " });
        out.extend_from_slice(self.display(name));
        if self.verbose != 0 {
            out.extend(std::iter::repeat_n(b' ', width.saturating_sub(self.width(name))));
        }
        if !symref.is_empty() {
            out.extend_from_slice(b" -> ");
            out.extend_from_slice(
                symref.strip_prefix(b"refs/remotes/").or_else(|| symref.strip_prefix(b"refs/heads/")).unwrap_or(symref),
            );
            return false;
        }
        if self.verbose != 0 {
            out.push(b' ');
        }
        self.verbose != 0
    }
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if change::handles(args) {
        return change::run(ctx, args);
    }
    let mut opts = List::default();
    let mut list = false;
    let mut current = false;
    let mut forwarded = Vec::new();
    let mut args = args.iter().peekable();
    let mut options = true;
    while let Some(arg) = args.next() {
        let bytes = arg.as_bytes();
        if !options || !bytes.starts_with(b"-") {
            opts.patterns.push(Pattern::new(bytes, false, false));
            continue;
        }
        match bytes {
            b"--" => options = false,
            b"--show-current" => current = true,
            b"--list" => list = true,
            b"--all" => opts.scope = Scope::Both,
            b"--remotes" => opts.scope = Scope::Remote,
            b"--verbose" => opts.verbose = opts.verbose.saturating_add(1),
            b"--no-color" | b"--color=never" => {}
            _ if bytes.starts_with(b"--") => {
                let key = bytes.split(|&b| b == b'=').next().unwrap_or_default();
                let required = match key {
                    b"--format" => {
                        opts.custom = true;
                        true
                    }
                    b"--sort" | b"--points-at" => true,
                    b"--merged" | b"--no-merged" | b"--contains" | b"--no-contains" => false,
                    _ => return Err(Error::unsupported("branch option")),
                };
                forwarded.push(arg.clone());
                if key == bytes && (required || args.peek().is_some_and(|v| !v.as_bytes().starts_with(b"-"))) {
                    forwarded.push(args.next().ok_or_else(|| Error::invalid("missing branch argument"))?.clone());
                }
            }
            [b'-', flags @ ..] if !flags.is_empty() => {
                for flag in flags {
                    match flag {
                        b'a' => opts.scope = Scope::Both,
                        b'r' => opts.scope = Scope::Remote,
                        b'v' => opts.verbose = opts.verbose.saturating_add(1),
                        b'l' => list = true,
                        _ => return Err(Error::unsupported("branch option")),
                    }
                }
            }
            _ => return Err(Error::unsupported("branch operation")),
        }
    }
    if !opts.patterns.is_empty() && !list {
        return Err(Error::unsupported("branch creation"));
    }
    if current {
        let name = match ctx.repo.layout.format {
            Format::Sha1 => revision::head::<Sha1>(&ctx.repo.layout)?.name,
            Format::Sha256 => revision::head::<Sha256>(&ctx.repo.layout)?.name,
        };
        if let Some(branch) = name.strip_prefix(b"refs/heads/") {
            ctx.line(branch)?;
        }
        return Ok(ExitStatus::Success);
    }
    for_each_ref::branches(ctx, &forwarded, &opts)
}

pub(crate) fn detached<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    store: &ObjectStore<H>,
    head: Id<H>,
) -> Result<Vec<u8>> {
    let log = refs.reflog(RefName::new(b"HEAD")?)?;
    for entry in log.entries().rev() {
        let Some(movement) = entry.message.strip_prefix(b"checkout: moving from ") else { continue };
        let Some(split) = movement.windows(4).position(|w| w == b" to ") else { continue };
        let Some(to) = movement.get(split.saturating_add(4)..) else { continue };
        let mut label =
            if entry.new == head { b"(HEAD detached at ".to_vec() } else { b"(HEAD detached from ".to_vec() };
        let mut named = false;
        if let Ok(rev) = revision::resolve::<H>(ctx, to)
            && let Some(name) = rev.name
            && (rev.id == entry.new
                || fori_history::peel(store, rev.id, fori_history::Peel::Tags, &mut Vec::new())?.0 == entry.new)
        {
            label.extend_from_slice(
                name.strip_prefix(b"refs/tags/").or_else(|| name.strip_prefix(b"refs/remotes/")).unwrap_or(&name),
            );
            named = true;
        }
        if !named {
            let hex = entry.new.hex();
            label.extend_from_slice(revision::abbreviated(
                store,
                entry.new,
                &hex,
                revision::minimum(&ctx.repo.config, store)?,
            )?);
        }
        label.push(b')');
        return Ok(label);
    }
    Ok(b"(no branch)".to_vec())
}
