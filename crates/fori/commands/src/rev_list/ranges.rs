use crate::{Context, revision};
use fori_core::{Error, HashKind, Id, ObjectKind, Result};
use fori_history::{Commit, Graph, History, Overrides, Tag};
use fori_odb::ObjectStore;
use fori_refs::{RefName, Target};
use std::{io::ErrorKind, path::Path};

fn optional(path: &Path) -> Result<Vec<u8>> {
    match std::fs::read(path) {
        Ok(data) => Ok(data),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(Error::io("read", path, e)),
    }
}

pub(crate) fn history<'a, H: HashKind>(ctx: &Context<'_>, store: &'a ObjectStore<H>) -> Result<History<'a, H>> {
    let layout = &ctx.repo.layout;
    let mut overrides = Overrides::default();
    overrides.read_grafts(&optional(&layout.common_dir.join("info/grafts"))?, |_| eprintln!("error: bad graft data"));
    let shallow = optional(&layout.common_dir.join("shallow"))?;
    if !shallow.is_empty() {
        overrides.read_shallow(&shallow)?;
    }
    if ctx.repo.config.boolean("core.usereplacerefs", true)? && std::env::var_os("GIT_NO_REPLACE_OBJECTS").is_none() {
        let prefix = b"refs/replace/";
        for (name, target) in revision::refs::<H>(layout)?.scan(prefix)? {
            if let Some(id) = name.strip_prefix(prefix).and_then(Id::from_hex) {
                let Target::Direct(replacement, _) = target else {
                    return Err(Error::unsupported("symbolic replacement"));
                };
                overrides.replace(id, replacement);
            }
        }
    }
    let graph = if overrides.allows_graph() && ctx.repo.config.boolean("core.commitgraph", true)? {
        Graph::open(&layout.objects_dir)
    } else {
        None
    };
    Ok(History::with_graph(store, overrides, graph))
}

fn peel<H: HashKind>(store: &ObjectStore<H>, mut id: Id<H>, buf: &mut Vec<u8>) -> Result<Option<Id<H>>> {
    for _ in 0..64 {
        match store.header(&id)?.0 {
            ObjectKind::Commit => return Ok(Some(id)),
            ObjectKind::Tag => {
                store.read(&id, buf)?;
                id = Tag::parse(buf)?.target;
            }
            _ => return Ok(None),
        }
    }
    Err(Error::corrupt("too many nested tags"))
}

fn refs<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    prefix: &[u8],
    glob: Option<&[u8]>,
) -> Result<Vec<Id<H>>> {
    let pattern = glob.map(|g| {
        let mut bytes = [prefix, g].concat();
        if !g.iter().any(|b| b"*?[".contains(b)) {
            if !bytes.ends_with(b"/") {
                bytes.push(b'/');
            }
            bytes.push(b'*');
        }
        fori_repo::Pattern::new(&bytes, false, false)
    });
    let refs = revision::refs::<H>(&ctx.repo.layout)?;
    let mut tips = Vec::new();
    let mut buf = Vec::new();
    for (name, target) in refs.scan(prefix)? {
        if pattern.as_ref().is_some_and(|p| !p.matches(&name)) {
            continue;
        }
        let id = match target {
            Target::Direct(id, _) => id,
            Target::Symbolic(_) => {
                let Some(id) = refs.resolve(RefName::new(&name)?)?.id else { continue };
                id
            }
        };
        if let Some(commit) = peel(store, id, &mut buf)? {
            tips.push(commit);
        }
    }
    if prefix == b"refs/"
        && let Some(id) = revision::head(&ctx.repo.layout)?.id
    {
        tips.push(id);
    }
    Ok(tips)
}

pub(crate) fn commit<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, arg: &[u8]) -> Result<Id<H>> {
    let mut buf = Vec::new();
    if let Some(text) = arg.strip_prefix(b":/") {
        if text.iter().any(|b| b"!^$.*[\\".contains(b)) {
            return Err(Error::unsupported("revision message pattern"));
        }
        let tips = refs(ctx, store, b"refs/", None)?;
        let mut history = history(ctx, store)?;
        for id in history.walk(&tips, Default::default())? {
            let id = id?;
            store.read(&id, &mut buf)?;
            if text.is_empty() || Commit::<H>::parse(&buf)?.message().windows(text.len()).any(|w| w == text) {
                return Ok(id);
            }
        }
        return Err(Error::invalid("no matching commit"));
    }
    let rev = revision::resolve(ctx, if arg.is_empty() { b"HEAD" } else { arg })?;
    peel(store, rev.id, &mut buf)?.ok_or_else(|| Error::invalid("expected commit"))
}

#[derive(Default)]
pub(crate) struct Range<H: HashKind> {
    pub tips: Vec<Id<H>>,
    pub negative: Vec<Id<H>>,
    pub left: Vec<Id<H>>,
    inverted: bool,
}

impl<H: HashKind> Range<H> {
    fn side(&mut self, negative: bool) -> &mut Vec<Id<H>> {
        if self.inverted ^ negative { &mut self.negative } else { &mut self.tips }
    }

    pub(crate) fn add(
        &mut self,
        ctx: &Context<'_>,
        store: &ObjectStore<H>,
        history: &mut History<'_, H>,
        arg: &[u8],
    ) -> Result<()> {
        let mut parts = arg.splitn(2, |&b| b == b'=');
        let key = parts.next().unwrap_or_default();
        let glob = parts.next();
        let prefix: &[u8] = match key {
            b"--not" if glob.is_none() => {
                self.inverted = !self.inverted;
                return Ok(());
            }
            b"--all" if glob.is_none() => b"refs/",
            b"--branches" => b"refs/heads/",
            b"--tags" => b"refs/tags/",
            b"--remotes" => b"refs/remotes/",
            _ if arg.starts_with(b"-") => return Err(Error::unsupported("revision option")),
            _ => b"",
        };
        if !prefix.is_empty() {
            self.side(false).extend(refs(ctx, store, prefix, glob)?);
        } else if let Some(i) = arg.windows(2).position(|w| w == b"..") {
            let (first, rest) = arg.split_at(i);
            let left = commit(ctx, store, first)?;
            if let Some(last) = rest.strip_prefix(b"...") {
                let right = commit(ctx, store, last)?;
                self.side(true).extend(history.merge_bases(left, &[right])?);
                self.side(false).extend([left, right]);
                self.left.push(left);
            } else {
                self.side(true).push(left);
                self.side(false).push(commit(
                    ctx,
                    store,
                    rest.strip_prefix(b"..").ok_or_else(|| Error::invalid("range"))?,
                )?);
            }
        } else if let Some(name) = arg.strip_prefix(b"^") {
            self.side(true).push(commit(ctx, store, name)?);
        } else if let Some(name) = arg.strip_suffix(b"^!").or_else(|| arg.strip_suffix(b"^@")) {
            let tip = commit(ctx, store, name)?;
            let exclude = arg.ends_with(b"!");
            if exclude {
                self.side(false).push(tip);
            }
            let pos = history.position(tip)?;
            for i in 0..history.get(pos)?.parents.len() {
                if let Some(&parent) = history.get(pos)?.parents.get(i) {
                    self.side(exclude).push(history.id(parent)?);
                }
            }
        } else {
            self.side(false).push(commit(ctx, store, arg)?);
        }
        Ok(())
    }
}
