//! Sort advertisements locally, loading object data only for requested keys.
mod identity;
mod message;
mod tracking;
use super::Row;
use crate::revision;
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_refs::{Next, Query, RefName, RefPage};
use fori_repo::{Config, Layout};
use identity::Identity;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
};

#[derive(PartialEq)]
enum Field {
    Name,
    Symref,
    Object,
    Kind,
    Size,
    Disk,
    Base,
    Tree,
    Parent,
    ParentCount,
    Tag,
    Target,
    TargetKind,
    Identity(Identity),
    Signature(Option<u8>),
    Message(message::Part, usize),
    ContentSize,
    Raw,
    Head,
    Remote(tracking::Remote),
    Describe(usize),
    Comparison(Vec<u8>),
    Empty,
}

impl Field {
    fn oid(&self) -> bool {
        matches!(self, Self::Object | Self::Tree | Self::Parent)
    }

    fn commit_link(&self) -> bool {
        matches!(self, Self::Tree | Self::Parent | Self::ParentCount)
    }

    fn tag_link(&self) -> bool {
        matches!(self, Self::Tag | Self::Target | Self::TargetKind)
    }
}

type Patterns = BTreeMap<Vec<u8>, (usize, bool)>;

#[derive(Default)]
pub(super) struct Keys {
    parsed: Vec<Key>,
    patterns: Patterns,
    error: Option<Error>,
}

impl Keys {
    pub(super) fn parse(sorts: Vec<&[u8]>, repository: bool) -> Result<Self> {
        let mut keys = Self::default();
        for raw in sorts {
            match Key::parse(raw, repository, &mut keys.patterns) {
                Ok(key) => keys.parsed.push(key),
                Err(e) if matches!(e.reason(), Reason::Unsupported(_)) => return Err(e),
                Err(e) => {
                    // Resolve earlier comparison bases before reporting a later bad atom.
                    keys.error = Some(e);
                    break;
                }
            }
        }
        Ok(keys)
    }
}

struct Key {
    field: Field,
    deref: bool,
    reverse: bool,
    version: bool,
    right: bool,
    strip: i32,
    short: Option<usize>,
}

// Alignment controls sort as constants. Validate the width but never allocate
// padding: ls-remote orders rows without formatting a ref-filter template.
fn align(arg: &[u8]) -> Result<()> {
    if arg.is_empty() {
        return Err(Error::invalid("expected format: %(align:<width>,<position>)"));
    }
    let position = |s: &[u8]| matches!(s, b"left" | b"right" | b"middle");
    let mut width = u32::MAX;
    for part in arg.split(|&b| b == b',') {
        if let Some(value) = part.strip_prefix(b"position=") {
            if !position(value) {
                return Err(Error::invalid(format!("unrecognized position:{}", String::from_utf8_lossy(value))));
            }
        } else if !position(part) {
            let value = part.strip_prefix(b"width=").unwrap_or(part);
            width =
                std::str::from_utf8(value.trim_ascii_start()).ok().and_then(|s| s.parse().ok()).ok_or_else(|| {
                    let prefix = if value == part { "unrecognized %(align) argument: " } else { "unrecognized width:" };
                    Error::invalid(format!("{prefix}{}", String::from_utf8_lossy(value)))
                })?;
        }
    }
    if width == u32::MAX {
        return Err(Error::invalid("positive width expected with the %(align) atom"));
    }
    Ok(())
}

impl Key {
    fn parse(raw: &[u8], repository: bool, patterns: &mut Patterns) -> Result<Self> {
        let key = raw.strip_prefix(b"-").unwrap_or(raw);
        let version = key.strip_prefix(b"version:").or_else(|| key.strip_prefix(b"v:"));
        let field = version.unwrap_or(key);
        let mut parts = field.strip_prefix(b"*").unwrap_or(field).splitn(2, |&b| b == b':');
        let atom = parts.next().unwrap_or_default();
        let mut arg = parts.next().unwrap_or_default();
        let identity = matches!(
            atom,
            b"author"
                | b"authorname"
                | b"authoremail"
                | b"authordate"
                | b"committer"
                | b"committername"
                | b"committeremail"
                | b"committerdate"
                | b"tagger"
                | b"taggername"
                | b"taggeremail"
                | b"taggerdate"
                | b"creator"
                | b"creatordate"
        );
        let object = identity
            || matches!(
                atom,
                b"objecttype"
                    | b"objectsize"
                    | b"objectname"
                    | b"deltabase"
                    | b"tree"
                    | b"parent"
                    | b"numparent"
                    | b"object"
                    | b"type"
                    | b"tag"
                    | b"describe"
                    | b"subject"
                    | b"body"
                    | b"trailers"
                    | b"contents"
                    | b"signature"
                    | b"raw"
                    | b"ahead-behind"
                    | b"is-base"
            );
        if object && !repository {
            return Err(Error::invalid(format!(
                "not a git repository, but the field '{}' requires access to object data",
                String::from_utf8_lossy(field)
            )));
        }
        let kind = match atom {
            b"refname" => Field::Name,
            b"symref" => Field::Symref,
            b"objectname" => Field::Object,
            b"tree" => Field::Tree,
            b"parent" => Field::Parent,
            b"numparent" => Field::ParentCount,
            b"tag" => Field::Tag,
            b"object" => Field::Target,
            b"type" => Field::TargetKind,
            b"objecttype" | b"deltabase" if !arg.is_empty() => {
                return Err(Error::invalid(format!("%({}) does not take arguments", String::from_utf8_lossy(atom))));
            }
            b"objecttype" => Field::Kind,
            b"deltabase" => Field::Base,
            b"objectsize" if arg.is_empty() => Field::Size,
            b"objectsize" if arg == b"disk" => Field::Disk,
            b"raw" if arg == b"size" => Field::Size,
            b"raw" if arg.is_empty() => Field::Raw,
            b"contents" if arg == b"size" => Field::ContentSize,
            // grab_sub_body_contents matches the whole spelling for legacy body.
            b"body" if arg.is_empty() && field.ends_with(b":") => Field::Message(message::Part::Empty, 0),
            b"subject" | b"body" | b"contents" | b"trailers" => Field::Message(message::Part::parse(atom, arg)?, 0),
            b"objectsize" | b"raw" if !arg.is_empty() => {
                return Err(Error::invalid(format!(
                    "unrecognized %({}) argument: {}",
                    String::from_utf8_lossy(atom),
                    String::from_utf8_lossy(arg)
                )));
            }
            b"" if matches!(field, b"" | b"*") => {
                return Err(Error::invalid(format!("malformed field name: {}", String::from_utf8_lossy(field))));
            }
            b"HEAD" if !arg.is_empty() => return Err(Error::invalid("%(HEAD) does not take arguments")),
            b"HEAD" if repository => Field::Head,
            // ls-remote's ref_array_push sets neither local flags nor branch kind.
            b"flag" | b"worktreepath" | b"then" | b"else" | b"end" => Field::Empty,
            b"rest" if arg.is_empty() => Field::Empty,
            b"rest" => return Err(Error::invalid("%(rest) does not take arguments")),
            b"if" if arg.is_empty() || arg.starts_with(b"equals=") || arg.starts_with(b"notequals=") => Field::Empty,
            b"if" => {
                return Err(Error::invalid(format!("unrecognized %(if) argument: {}", String::from_utf8_lossy(arg))));
            }
            b"align" => {
                align(arg)?;
                Field::Empty
            }
            b"color" if arg.is_empty() => return Err(Error::invalid("expected format: %(color:<color>)")),
            b"color" => {
                crate::colour::parse(arg).map_err(|_| {
                    Error::invalid(format!("unrecognized color: %(color:{})", String::from_utf8_lossy(arg)))
                })?;
                Field::Empty
            }
            b"upstream" | b"push" if repository && !field.starts_with(b"*push") => {
                let (remote, modifier) = tracking::Remote::parse(atom == b"push", arg);
                arg = modifier;
                Field::Remote(remote)
            }
            b"signature" => {
                crate::for_each_ref::Sort::parse(raw)?;
                // A trailing colon is an empty value, not the verifier transcript.
                if !field.contains(&b':') {
                    return Err(Error::unsupported("ls-remote sort key"));
                }
                let code = if arg.is_empty() { None } else { Some(crate::for_each_ref::signature_field(arg)?) };
                arg = b"";
                Field::Signature(code)
            }
            b"describe" | b"ahead-behind" | b"is-base" => {
                crate::for_each_ref::Sort::parse(raw)?;
                let value = if atom == b"describe" {
                    let next = patterns.len();
                    let (slot, direct) = patterns.entry(describe_args(arg)).or_insert((next, false));
                    *direct |= !field.starts_with(b"*");
                    Field::Describe(*slot)
                } else {
                    Field::Comparison(arg.to_vec())
                };
                arg = b"";
                value
            }
            b"upstream" | b"push" | b"HEAD" => return Err(Error::unsupported("ls-remote sort key")),
            _ if identity => Field::Identity(Identity::parse(field, version.is_some())?),
            _ if object => return Err(Error::unsupported("ls-remote sort key")),
            _ => return Err(Error::invalid(format!("unknown field name: {}", String::from_utf8_lossy(field)))),
        };
        let deref = field.starts_with(b"*");
        if deref && !repository {
            return Err(Error::unsupported("ls-remote sort key"));
        }
        let arg = if kind.tag_link()
            || matches!(
                kind,
                Field::ParentCount
                    | Field::Size
                    | Field::Disk
                    | Field::Identity(_)
                    | Field::Message(..)
                    | Field::ContentSize
            ) {
            &[][..]
        } else {
            arg
        };
        let short = if matches!(kind, Field::Empty) {
            None
        } else if arg == b"short" {
            if !repository {
                return Err(Error::unsupported("ls-remote sort key"));
            }
            Some(0)
        } else if kind.oid()
            && let Some(n) = arg.strip_prefix(b"short=")
        {
            let length = std::str::from_utf8(n.trim_ascii_start())
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .filter(|&n| n > 0)
                .ok_or_else(|| {
                    Error::invalid(format!(
                        "positive value expected '{}' in %({})",
                        String::from_utf8_lossy(n),
                        String::from_utf8_lossy(field)
                    ))
                })?;
            // ref-filter passes this unsigned value to a signed abbreviation API.
            Some(if length > i32::MAX as u32 { 0 } else { length.max(4) as usize })
        } else {
            None
        };
        let right = arg.starts_with(b"rstrip=");
        let strip = if arg.is_empty() || short.is_some() || matches!(kind, Field::Empty) {
            0
        } else if !kind.oid()
            && let Some(value) = arg
                .strip_prefix(b"strip=")
                .or_else(|| arg.strip_prefix(b"lstrip="))
                .or_else(|| arg.strip_prefix(b"rstrip="))
        {
            std::str::from_utf8(value.trim_ascii_start()).ok().and_then(|n| n.parse().ok()).ok_or_else(|| {
                let side = if right { "rstrip" } else { "lstrip" };
                Error::invalid(format!("Integer value expected refname:{side}={}", String::from_utf8_lossy(value)))
            })?
        } else {
            return Err(Error::invalid(format!(
                "unrecognized %({}) argument: {}",
                String::from_utf8_lossy(&field[..atom.len() + usize::from(deref)]),
                String::from_utf8_lossy(arg)
            )));
        };
        Ok(Self { field: kind, deref, reverse: raw.starts_with(b"-"), version: version.is_some(), right, strip, short })
    }

    fn name<'a, H: HashKind>(&self, row: &Row<H>, arena: &'a [u8], local: &Local<'a>) -> &'a [u8] {
        let name = match self.field {
            Field::Symref => row.target.as_ref().map_or(&[][..], |range| &arena[range.clone()]),
            Field::Head => return if arena[row.name.clone()] == local.head { b"*" } else { b" " },
            Field::Remote(field) => {
                local.tracking.get(&(&arena[row.name.clone()], field)).map_or(&[][..], Vec::as_slice)
            }
            // ls-remote never populates the local branch comparison arrays.
            Field::Empty | Field::Comparison(_) => return b"",
            _ => &arena[row.name.clone()],
        };
        if self.short.is_some() {
            return local.names.get(name).copied().unwrap_or(name);
        }
        if self.strip == 0 {
            return name;
        }
        // A negative count keeps that many components on the opposite side.
        let mut separators = name.iter().enumerate().filter(|(_, b)| **b == b'/');
        let n = self.strip.unsigned_abs() as usize - 1;
        let split = if self.right == (self.strip < 0) { separators.nth(n) } else { separators.nth_back(n) };
        match split {
            Some((at, _)) if self.right => &name[..at],
            Some((at, _)) => &name[at + 1..],
            None if self.strip < 0 => name,
            None => &[],
        }
    }
}

struct Local<'a> {
    tracking: &'a tracking::Values<'a>,
    head: Vec<u8>,
    names: BTreeMap<&'a [u8], &'a [u8]>,
}

// refs.c:refs_shorten_unambiguous_ref tries the most specific rule first.
fn variants(name: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    revision::REF_RULES
        .iter()
        .enumerate()
        .skip(1)
        .rev()
        .filter_map(move |(i, &(prefix, suffix))| Some((i, name.strip_prefix(prefix)?.strip_suffix(suffix)?)))
}

fn conflicts(i: usize, short: &[u8], strict: bool) -> impl Iterator<Item = Vec<u8>> + '_ {
    revision::REF_RULES
        .iter()
        .enumerate()
        .filter(move |&(j, _)| j < i || (strict && j > i))
        .map(move |(_, &(start, end))| [start, short, end].concat())
}

impl Local<'_> {
    fn resolve<H: HashKind>(&mut self, layout: &Layout, config: &Config, head: bool) -> Result<()> {
        let refs = revision::display_refs::<H>(layout)?;
        if head {
            let resolved = refs.resolve_for_display(RefName::new(b"HEAD")?)?;
            if resolved.id.is_some() {
                self.head = resolved.name;
            }
        }
        if self.names.is_empty() {
            return Ok(());
        }
        let strict = config.boolean("core.warnambiguousrefs", true)?;
        // Query the local namespace once. Never use a remote spelling as an arbitrary gitdir path.
        let names: BTreeSet<_> = self
            .names
            .keys()
            .flat_map(|name| variants(name))
            .flat_map(|(i, short)| conflicts(i, short, strict))
            .collect();
        let candidates: Vec<_> = names
            .iter()
            .filter_map(|name| RefName::new(name).ok())
            .filter(|name| name.is_root() || name.as_bytes().starts_with(b"refs/"))
            .collect();
        let mut page = RefPage::default();
        if refs.read_batch(Query::Candidates(&candidates), &mut page)? != Next::Done {
            return Err(Error::corrupt("incomplete reference lookup for short names"));
        }
        let existing: HashSet<_> = page.rows().map(|row| row.name).collect();
        for (&name, rendered) in &mut self.names {
            if let Some((_, short)) = variants(name).find(|&(i, short)| {
                !conflicts(i, short, strict).any(|candidate| existing.contains(candidate.as_slice()))
            }) {
                *rendered = short;
            }
        }
        Ok(())
    }
}

fn abbreviate<H: HashKind>(layout: &Layout, keys: &mut [Key], rows: &mut [Row<H>]) -> Result<()> {
    // Never interpret a local index using the peer's hash width.
    let store = if layout.format == H::FORMAT {
        Some(fori_odb::ObjectStore::<H>::open(
            &layout.objects_dir,
            &fori_odb::StoreOptions { alternates: layout.alternates.clone(), ..Default::default() },
        )?)
    } else {
        None
    };
    // builtin/ls-remote.c does not install core.abbrev as DEFAULT_ABBREV.
    let automatic = if keys.iter().any(|k| k.field.oid() && k.short == Some(0)) {
        store.as_ref().map_or(Ok(7), revision::auto_minimum)?
    } else {
        0
    };
    let mut minimum = H::LEN * 2;
    for key in keys.iter_mut() {
        if key.field.oid()
            && let Some(width) = &mut key.short
        {
            if *width == 0 {
                *width = automatic;
            }
            *width = (*width).min(H::LEN * 2);
            minimum = minimum.min(*width);
        }
    }
    let Some(store) = store else { return Ok(()) };
    if !keys.iter().any(|k| k.field == Field::Object && !k.deref && k.short.is_some()) {
        return Ok(());
    }
    let ids: Vec<_> = rows.iter().map(|r| r.id).collect();
    let mut widths = vec![0; ids.len()];
    store.abbreviations(&ids, minimum, &mut widths)?;
    for (row, width) in rows.iter_mut().zip(widths) {
        row.width = width;
    }
    Ok(())
}

struct LinkedId<H: HashKind> {
    id: Id<H>,
    width: usize,
}

enum Links<H: HashKind> {
    Commit { tree: LinkedId<H>, parents: Vec<LinkedId<H>> },
    Tag { name: Vec<u8>, target: Id<H>, kind: ObjectKind },
}

impl<H: HashKind> Links<H> {
    fn render(&self, key: &Key, out: &mut Vec<u8>) {
        let append = |out: &mut Vec<u8>, link: &LinkedId<H>| {
            let width = key.short.unwrap_or(H::LEN * 2).max(link.width);
            out.extend_from_slice(&link.id.hex().as_bytes()[..width]);
        };
        match (self, &key.field) {
            (Self::Commit { tree, .. }, Field::Tree) => append(out, tree),
            (Self::Commit { parents, .. }, Field::Parent) => {
                for parent in parents {
                    if !out.is_empty() {
                        out.push(b' ');
                    }
                    append(out, parent);
                }
            }
            (Self::Tag { name, .. }, Field::Tag) => out.extend_from_slice(name),
            (Self::Tag { target, .. }, Field::Target) => out.extend_from_slice(target.hex().as_bytes()),
            (Self::Tag { kind, .. }, Field::TargetKind) => out.extend_from_slice(kind.name().as_bytes()),
            _ => (),
        }
    }
}

struct Metadata<H: HashKind> {
    kind: Option<ObjectKind>,
    size: u64,
    disk: u64,
    base: Id<H>,
    peeled: Option<Id<H>>,
    width: usize,
    people: [Box<[identity::Value]>; 2],
    message: Option<Box<message::Cache>>,
    links: Option<Box<Links<H>>>,
}

#[derive(Default)]
struct Body<'a> {
    people: Vec<&'a Identity>,
    signatures: Vec<u8>,
    messages: Vec<&'a message::Part>,
    content_size: bool,
    raw: bool,
    commit: bool,
    tag: bool,
}

impl Body<'_> {
    fn needed(&self) -> bool {
        self.commit
            || self.tag
            || self.raw
            || self.content_size
            || !self.people.is_empty()
            || !self.messages.is_empty()
            || !self.signatures.is_empty()
    }
}

// ref-filter verifies each advertised row once, not each unique commit.
// A tag and its synthetic ^{} row share a name start but have distinct ends.
type Signatures = HashMap<(usize, usize, u8), Vec<u8>>;

fn signature_details<H: HashKind>(ctx: &crate::Context<'_>, raw: &[u8]) -> Result<crate::log::signatures::Details> {
    let commit = fori_history::Commit::<H>::parse(raw)?;
    let Some((_, range)) = commit.signatures().find(|(format, _)| *format == H::FORMAT) else {
        return Ok(Default::default());
    };
    // Match Git's provider and signer checks before invoking a local helper.
    let first = raw[range].split(|&b| b == b'\n').next().unwrap_or_default();
    let armor = first.splitn(2, |&b| b == b' ').nth(1).unwrap_or_default();
    if !fori_history::detached_signature(armor).is_some_and(|marker| marker.start == 0) {
        return Err(Error::invalid("bad/incompatible signature"));
    }
    let identity = commit.headers().find_map(|h| h.value(b"committer")).unwrap_or_default();
    let identity = identity.split(|&b| b == b'\n' || b == 0).next().unwrap_or_default();
    if !identity.splitn(2, |&b| b == b'<').nth(1).is_some_and(|mail| mail.contains(&b'>')) {
        return Ok(Default::default());
    }
    crate::log::signatures::Details::read::<H>(ctx, raw, false)
}

struct Objects<H: HashKind> {
    store: fori_odb::ObjectStore<H>,
    replacements: fori_history::Overrides<H>,
    header: bool,
    storage: bool,
    deref: bool,
    scratch: Vec<u8>,
    loaded: Option<Id<H>>,
    ancestry: bool,
    mailmap: Option<crate::pretty::mailmap::Map>,
    cache: HashMap<Id<H>, Metadata<H>>,
    signatures: Signatures,
}

impl<H: HashKind> Objects<H> {
    // Unlike a physical peel, every link can have a local replacement. Keep
    // logical IDs for *objectname and verify declared types even on cache hits.
    fn load(&mut self, id: Id<H>, depth: usize) -> Result<()> {
        if self.cache.contains_key(&id) {
            return Ok(());
        }
        if depth == 64 {
            return Err(Error::invalid("bad tag"));
        }
        let physical = self.replacements.resolve(id)?;
        let (kind, size) = if self.header {
            let (kind, size) = self.store.header(&physical)?;
            (Some(kind), size)
        } else {
            (None, 0)
        };
        let peeled = if self.deref && kind == Some(ObjectKind::Tag) {
            if self.store.read(&physical, &mut self.scratch)? != ObjectKind::Tag {
                return Err(Error::invalid("bad tag"));
            }
            self.loaded = Some(physical);
            let tag = fori_history::Tag::<H>::parse(&self.scratch)?;
            let (next, declared) = (tag.target, tag.kind);
            self.load(next, depth + 1).map_err(|e| match e.reason() {
                Reason::Missing(_) => Error::invalid("bad tag"),
                _ => e,
            })?;
            let target = &self.cache[&next];
            if target.kind != Some(declared) {
                return Err(Error::invalid("bad tag"));
            }
            Some(target.peeled.unwrap_or(next))
        } else {
            None
        };
        let (disk, base) = if self.storage { self.store.storage(&physical)? } else { (0, Id::null()) };
        self.cache.insert(
            id,
            Metadata {
                kind,
                size,
                disk,
                base,
                peeled,
                width: 0,
                people: Default::default(),
                message: None,
                links: None,
            },
        );
        Ok(())
    }

    fn bodies(&mut self, ctx: &crate::Context<'_>, row: &Row<H>, fields: &[Body<'_>; 2]) -> Result<()> {
        let id = row.id;
        // Direct and peeled views may request different fields of the same object.
        for (view, target) in [Some(id), self.cache[&id].peeled].into_iter().enumerate() {
            let Some(target) = target else { continue };
            let fields = &fields[view];
            if !fields.needed() {
                continue;
            }
            let info = self.cache.get_mut(&target).ok_or_else(|| Error::invalid("missing sort target"))?;
            let Some(kind) = info.kind else { continue };
            let text = matches!(kind, ObjectKind::Commit | ObjectKind::Tag);
            // ref-filter parses the commit even for an inapplicable tag atom.
            if kind == ObjectKind::Commit && !self.ancestry {
                crate::ranges::read_ancestry_from(&ctx.repo.layout.common_dir, &mut self.replacements, None)?;
                self.ancestry = true;
            }
            let links =
                text && info.links.is_none() && if kind == ObjectKind::Commit { fields.commit } else { fields.tag };
            let people = text && !fields.people.is_empty() && info.people[view].is_empty();
            let cached = info.message.as_deref();
            let messages = text
                && ((!fields.messages.is_empty() && cached.is_none_or(|m| m.parts[view].is_empty()))
                    || (fields.content_size && cached.is_none_or(|m| m.size.is_none())));
            let raw = fields.raw && cached.is_none_or(|m| m.raw.is_none());
            let verify = kind == ObjectKind::Commit && !fields.signatures.is_empty();
            if !links && !people && !messages && !raw && !verify {
                continue;
            }
            let data = if let Some(bytes) = cached.and_then(|m| m.raw.as_deref()) {
                bytes
            } else {
                let physical = self.replacements.resolve(target)?;
                if self.loaded != Some(physical) {
                    if self.store.read(&physical, &mut self.scratch)? != kind {
                        return Err(Error::corrupt("object type changed during sort"));
                    }
                    self.loaded = Some(physical);
                }
                &self.scratch
            };
            if links {
                info.links = Some(Box::new(if kind == ObjectKind::Commit {
                    let commit = fori_history::Commit::<H>::parse(data)?;
                    let link = |id| LinkedId { id, width: 0 };
                    let parents = match self.replacements.parents(target) {
                        Some(ids) => ids.iter().copied().map(link).collect(),
                        None => commit.parents().map(link).collect(),
                    };
                    Links::Commit { tree: link(commit.tree), parents }
                } else {
                    // %(object) is the immediate declared target, not the peeled object.
                    let tag = fori_history::Tag::<H>::parse(data)?;
                    Links::Tag { name: tag.name.to_vec(), target: tag.target, kind: tag.kind }
                }));
            }
            if verify {
                let details = signature_details::<H>(ctx, data)?;
                for &code in &fields.signatures {
                    let mut value = Vec::new();
                    details.field(code, &mut value)?;
                    self.signatures.insert((row.name.end, view, code), value);
                }
            }
            if people {
                info.people[view] = fields
                    .people
                    .iter()
                    .map(|field| field.render(kind, data, ctx, &mut self.mailmap))
                    .collect::<Result<_>>()?;
            }
            if messages {
                info.message.get_or_insert_default().populate(view, &fields.messages, &self.scratch);
            }
            if raw {
                info.message.get_or_insert_default().raw = Some(std::mem::take(&mut self.scratch).into_boxed_slice());
                self.loaded = None;
            }
        }
        Ok(())
    }
}

// A batch of abbreviated targets needs all IDs before sorting. Visit leaves
// in merge comparison order: in a triple the right pair is compared first.
fn visit_pairs<T>(rows: &[T], visit: &mut impl FnMut(&T) -> Result<()>) -> Result<()> {
    match rows {
        [a, b, c] => {
            visit(b)?;
            visit(c)?;
            visit(a)
        }
        [a, b] => {
            visit(a)?;
            visit(b)
        }
        [] | [_] => Ok(()),
        _ => {
            let (left, right) = rows.split_at(rows.len() / 2);
            visit_pairs(left, visit)?;
            visit_pairs(right, visit)
        }
    }
}

// ref-filter accepts signed decimal abbreviation widths, unlike pretty placeholders.
fn describe_args(args: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for option in args.split(|&c| c == b',') {
        if !out.is_empty() {
            out.push(b',');
        }
        if let Some(value) = option.strip_prefix(b"abbrev=") {
            let value = value.trim_ascii_start();
            out.extend_from_slice(b"abbrev=");
            out.extend_from_slice(value.strip_prefix(b"+").or_else(|| value.strip_prefix(b"-")).unwrap_or(value));
        } else {
            out.extend_from_slice(option);
        }
    }
    out
}

fn validate_bases<H: HashKind>(ctx: &crate::Context<'_>, keys: &[Key]) -> Result<()> {
    let store = ctx.display_objects::<H>()?;
    let mut checked = HashSet::new();
    for key in keys {
        if let Field::Comparison(arg) = &key.field
            && checked.insert(arg)
        {
            crate::for_each_ref::comparison_base(ctx, &store, arg)?;
        }
    }
    Ok(())
}

type Descriptions<H> = [HashMap<Id<H>, Vec<u8>>];

// ref-filter populates all requested atoms on first comparison, even secondary keys.
fn sort_objects<H: HashKind>(
    ctx: &crate::Context<'_>,
    keys: &[Key],
    patterns: Patterns,
    rows: &mut [Row<H>],
    arena: &[u8],
    mut compare: impl FnMut(&Row<H>, &Row<H>, &HashMap<Id<H>, Metadata<H>>, &Descriptions<H>, &Signatures) -> Ordering,
) -> Result<()> {
    let deref = !patterns.is_empty() || keys.iter().any(|k| k.deref);
    let missing = |row: &Row<H>| {
        Error::invalid(format!("missing object {} for {}", row.id, String::from_utf8_lossy(&arena[row.name.clone()])))
    };
    if ctx.repo.layout.format != H::FORMAT {
        return visit_pairs(rows, &mut |row| Err(missing(row)));
    }
    let mut fields = [Body::default(), Body::default()];
    for key in keys {
        let view = &mut fields[usize::from(key.deref)];
        view.commit |= key.field.commit_link();
        view.tag |= key.field.tag_link();
        match &key.field {
            Field::Identity(person) => view.people.push(person),
            Field::Signature(Some(code)) if !view.signatures.contains(code) => view.signatures.push(*code),
            Field::Message(part, _) => view.messages.push(part),
            Field::Raw => view.raw = true,
            Field::ContentSize => view.content_size = true,
            _ => (),
        }
    }
    let bodies = fields.iter().any(Body::needed);
    let mut objects = Objects {
        store: ctx.objects::<H>()?,
        replacements: crate::ranges::display_overrides(ctx)?,
        header: bodies
            || deref
            || keys.iter().any(|k| matches!(k.field, Field::Kind | Field::Size | Field::Signature(_))),
        storage: keys.iter().any(|k| matches!(k.field, Field::Disk | Field::Base)),
        deref,
        scratch: Vec::new(),
        loaded: None,
        ancestry: false,
        mailmap: None,
        cache: HashMap::new(),
        signatures: HashMap::new(),
    };
    let read = |objects: &mut Objects<H>, row: &Row<H>| -> Result<()> {
        objects.load(row.id, 0).and_then(|()| if bodies { objects.bodies(ctx, row, &fields) } else { Ok(()) }).map_err(
            |e| match e.reason() {
                Reason::Missing(_) => missing(row),
                _ => e,
            },
        )
    };
    let short =
        |field| keys.iter().any(|k| k.field == field && k.short.is_some() && (k.deref || field != Field::Object));
    let (peeled, trees, parents) = (short(Field::Object), short(Field::Tree), short(Field::Parent));
    let prepared =
        peeled || trees || parents || !patterns.is_empty() || fields.iter().any(|f| !f.signatures.is_empty());
    if prepared {
        visit_pairs(rows, &mut |row| read(&mut objects, row))?;
    }
    // Compile each local tag selection once. Aliases and peeled advertisements
    // share the commit's description; no ancestry walks in the comparator.
    let mut descriptions = vec![HashMap::new(); patterns.len()];
    for (args, (index, direct)) in patterns {
        let mut description = crate::describe::Description::from_args(ctx, &objects.store, &args)?;
        for row in rows.iter() {
            let Some(id) = objects.cache[&row.id].peeled.or_else(|| direct.then_some(row.id)) else { continue };
            if objects.cache[&id].kind == Some(ObjectKind::Commit)
                && let std::collections::hash_map::Entry::Vacant(slot) = descriptions[index].entry(id)
            {
                description.render(&objects.store, id, slot.insert(Vec::new()))?;
            }
        }
    }
    if peeled || trees || parents {
        let min = keys.iter().filter(|k| k.field.oid()).filter_map(|k| k.short).min().unwrap_or(4);
        let targets: HashSet<_> = objects.cache.values().filter_map(|m| m.peeled).collect();
        // Keep lookup order independent of the cache's hash seed and batch
        // each commit once even when many advertised names point at it.
        let mut entries: Vec<_> = objects.cache.iter_mut().collect();
        entries.sort_unstable_by_key(|(id, _)| **id);
        let mut ids = Vec::new();
        let mut slots = Vec::new();
        for (&id, info) in entries {
            if peeled && targets.contains(&id) {
                ids.push(id);
                slots.push(&mut info.width);
            }
            if let Some(Links::Commit { tree, parents: list }) = info.links.as_deref_mut() {
                if trees {
                    ids.push(tree.id);
                    slots.push(&mut tree.width);
                }
                if parents {
                    for link in list {
                        ids.push(link.id);
                        slots.push(&mut link.width);
                    }
                }
            }
        }
        let mut widths = vec![0; ids.len()];
        objects.store.abbreviations(&ids, min, &mut widths)?;
        for (slot, width) in slots.into_iter().zip(widths) {
            *slot = width;
        }
    }
    merge(rows, &mut Vec::with_capacity(rows.len() / 2), &mut |a, b| {
        if !prepared {
            read(&mut objects, a)?;
            read(&mut objects, b)?;
        }
        Ok(compare(a, b, &objects.cache, &descriptions, &objects.signatures))
    })
}

pub(super) fn apply<H: HashKind>(
    config: &Config,
    ctx: Option<&crate::Context<'_>>,
    mut sort: Keys,
    rows: &mut [Row<H>],
    arena: &[u8],
    requested: Option<&[u8]>,
) -> Result<()> {
    let keys = &mut sort.parsed;
    if let Some(ctx) = ctx
        && keys.iter().any(|key| matches!(key.field, Field::Comparison(_)))
    {
        match ctx.repo.layout.format {
            Format::Sha1 => validate_bases::<Sha1>(ctx, keys)?,
            Format::Sha256 => validate_bases::<Sha256>(ctx, keys)?,
        }
    }
    if let Some(error) = sort.error {
        return Err(error);
    }
    if keys.is_empty() || rows.len() < 2 {
        return Ok(());
    }
    let tracking = match ctx {
        Some(ctx) if keys.iter().any(|k| matches!(k.field, Field::Remote(_))) => match ctx.repo.layout.format {
            Format::Sha1 => tracking::collect::<Sha1, H>(ctx, keys, rows, arena, requested)?,
            Format::Sha256 => tracking::collect::<Sha256, H>(ctx, keys, rows, arena, requested)?,
        },
        _ => tracking::Values::new(),
    };
    let mut local = Local { tracking: &tracking, names: BTreeMap::new(), head: Vec::new() };
    if let Some(ctx) = ctx {
        let layout = &ctx.repo.layout;
        let short = |field: Field| keys.iter().any(|k| k.short.is_some() && k.field == field);
        if short(Field::Name) {
            for row in rows.iter() {
                let name = &arena[row.name.clone()];
                local.names.insert(name, name);
            }
        }
        if short(Field::Symref) {
            for range in rows.iter().filter_map(|r| r.target.clone()) {
                let name = &arena[range];
                local.names.insert(name, name);
            }
        }
        for push in [false, true] {
            let field = tracking::Remote::target(push);
            if short(Field::Remote(field)) {
                for row in rows.iter() {
                    if let Some(name) = tracking.get(&(&arena[row.name.clone()], field)) {
                        local.names.insert(name, name);
                    }
                }
            }
        }
        let head = keys.iter().any(|k| matches!(k.field, Field::Head));
        if head || !local.names.is_empty() {
            match layout.format {
                Format::Sha1 => local.resolve::<Sha1>(layout, config, head)?,
                Format::Sha256 => local.resolve::<Sha256>(layout, config, head)?,
            }
        }
        if short(Field::Object) || short(Field::Tree) || short(Field::Parent) {
            abbreviate(layout, keys, rows)?;
        }
    }
    let mut people = [0, 0];
    let mut messages = [0, 0];
    for key in keys.iter_mut() {
        let (slot, counts) = match &mut key.field {
            Field::Identity(person) => (&mut person.slot, &mut people),
            Field::Message(_, slot) => (slot, &mut messages),
            _ => continue,
        };
        let next = &mut counts[usize::from(key.deref)];
        *slot = *next;
        *next += 1;
    }
    let empty_person = identity::Value::default();
    let mut date_initialized = false;
    let mut suffixes = None;
    let mut rendered = (Vec::new(), Vec::new());
    let mut compare = |a: &Row<H>,
                       b: &Row<H>,
                       cache: &HashMap<Id<H>, Metadata<H>>,
                       descriptions: &Descriptions<H>,
                       signatures: &Signatures| {
        // ref-filter.c: the last key is primary. Reverse only that key, not ties.
        for (priority, key) in keys.iter().rev().enumerate() {
            let mut bytes = |left: &[u8], right: &[u8]| {
                if key.version && left != right {
                    let suffixes = suffixes.get_or_insert_with(|| super::version_suffixes(config));
                    super::version_with_suffixes(left, right, suffixes)
                } else {
                    left.cmp(right)
                }
            };
            let target = |row: &Row<H>| if key.deref { cache[&row.id].peeled } else { Some(row.id) };
            let metadata = |row: &Row<H>| target(row).map(|id| &cache[&id]);
            let order = match key.field {
                Field::Signature(code) => {
                    let value = |row: &Row<H>| {
                        code.and_then(|c| signatures.get(&(row.name.end, usize::from(key.deref), c)))
                            .map_or(&[][..], Vec::as_slice)
                    };
                    bytes(value(a), value(b))
                }
                Field::Describe(slot) => {
                    let value = |row: &Row<H>| {
                        let id = cache[&row.id].peeled.or_else(|| (!key.deref).then_some(row.id));
                        id.and_then(|id| descriptions[slot].get(&id)).map_or(&[][..], Vec::as_slice)
                    };
                    bytes(value(a), value(b))
                }
                Field::Raw => {
                    let raw = |row| {
                        let value = metadata(row).and_then(|m| m.message.as_ref()?.raw.as_deref()).unwrap_or_default();
                        if key.version { value.split(|&b| b == 0).next().unwrap_or_default() } else { value }
                    };
                    bytes(raw(a), raw(b))
                }
                Field::Message(_, slot) => {
                    let value = |row| {
                        metadata(row)
                            .and_then(|m| m.message.as_ref()?.parts[usize::from(key.deref)].get(slot))
                            .map_or(&[][..], Vec::as_slice)
                    };
                    bytes(value(a), value(b))
                }
                Field::Identity(ref person) => {
                    let value = |row| {
                        metadata(row)
                            .and_then(|m| m.people[usize::from(key.deref)].get(person.slot))
                            .unwrap_or(&empty_person)
                    };
                    let (left, right) = (value(a), value(b));
                    // cmp_ref_sorting selects the primary comparison mode before
                    // populating the first date; secondary fields are already rendered.
                    let initial = priority == 0 && !date_initialized && (left.time.is_some() || right.time.is_some());
                    date_initialized |= initial;
                    if !key.version && (person.numeric() || initial) {
                        left.time.unwrap_or(0).cmp(&right.time.unwrap_or(0))
                    } else {
                        bytes(&left.text, &right.text)
                    }
                }
                Field::Kind => {
                    let kind = |row| metadata(row).and_then(|m| m.kind).map_or(&[][..], |k| k.name().as_bytes());
                    bytes(kind(a), kind(b))
                }
                Field::Tree | Field::Parent | Field::Tag | Field::Target | Field::TargetKind => {
                    for (buf, row) in [(&mut rendered.0, a), (&mut rendered.1, b)] {
                        buf.clear();
                        if let Some(links) = metadata(row).and_then(|m| m.links.as_deref()) {
                            links.render(key, buf);
                        }
                    }
                    bytes(&rendered.0, &rendered.1)
                }
                Field::Size | Field::Disk | Field::ParentCount | Field::ContentSize => {
                    let size = |row| {
                        let m = metadata(row)?;
                        match key.field {
                            Field::Disk => Some(m.disk),
                            Field::ContentSize => m.message.as_ref()?.size,
                            Field::ParentCount => match m.links.as_deref()? {
                                Links::Commit { parents, .. } => Some(parents.len() as u64),
                                _ => None,
                            },
                            _ => Some(m.size),
                        }
                    };
                    let (x, y) = (size(a), size(b));
                    // Missing numeric atoms compare as zero, but render as empty strings.
                    if key.version {
                        let text = |n: Option<u64>| n.map(|v| v.to_string()).unwrap_or_default();
                        bytes(text(x).as_bytes(), text(y).as_bytes())
                    } else {
                        x.unwrap_or(0).cmp(&y.unwrap_or(0))
                    }
                }
                Field::Object | Field::Base => {
                    let id = |row| if key.field == Field::Base { metadata(row).map(|m| m.base) } else { target(row) };
                    let (x, y) = (id(a), id(b));
                    if key.short.is_none() && !key.version {
                        x.cmp(&y)
                    } else {
                        let min = key.short.unwrap_or(H::LEN * 2);
                        let width = |row: &Row<H>| {
                            min.max(if key.deref { metadata(row).map_or(0, |m| m.width) } else { row.width })
                        };
                        let (x, y) = (x.map(|id| id.hex()), y.map(|id| id.hex()));
                        bytes(
                            x.as_ref().map_or(&[], |h| &h.as_bytes()[..width(a)]),
                            y.as_ref().map_or(&[], |h| &h.as_bytes()[..width(b)]),
                        )
                    }
                }
                Field::Name | Field::Symref if key.deref => {
                    for (buf, row) in [(&mut rendered.0, a), (&mut rendered.1, b)] {
                        buf.clear();
                        buf.extend_from_slice(key.name(row, arena, &local));
                        buf.extend_from_slice(b"^{}");
                    }
                    bytes(&rendered.0, &rendered.1)
                }
                _ => bytes(key.name(a, arena, &local), key.name(b, arena, &local)),
            };
            if order != Ordering::Equal {
                return if key.reverse { order.reverse() } else { order };
            }
        }
        arena[a.name.clone()].cmp(&arena[b.name.clone()])
    };
    if let Some(ctx) = ctx
        && keys.iter().any(|k| {
            k.deref
                || k.field.commit_link()
                || k.field.tag_link()
                || matches!(
                    k.field,
                    Field::Kind
                        | Field::Size
                        | Field::Disk
                        | Field::Base
                        | Field::Describe(_)
                        | Field::Identity(_)
                        | Field::Signature(_)
                        | Field::Message(..)
                        | Field::ContentSize
                        | Field::Raw
                )
        })
    {
        return sort_objects(ctx, keys, sort.patterns, rows, arena, compare);
    }
    let empty = HashMap::new();
    let signatures = Signatures::new();
    if keys.iter().any(|key| key.version)
        && (config.raw("versionsort.suffix").is_some() || config.raw("versionsort.prereleasesuffix").is_some())
    {
        merge(rows, &mut Vec::with_capacity(rows.len() / 2), &mut |a, b| Ok(compare(a, b, &empty, &[], &signatures)))?;
    } else {
        rows.sort_unstable_by(|a, b| compare(a, b, &empty, &[], &signatures));
    }
    Ok(())
}

// Git's compat/qsort_s.c comparison order determines the first missing object
// and can affect pair-dependent version suffix precedence.
fn merge<T: Clone>(
    rows: &mut [T],
    left: &mut Vec<T>,
    compare: &mut impl FnMut(&T, &T) -> Result<Ordering>,
) -> Result<()> {
    let mid = rows.len() / 2;
    if mid == 0 {
        return Ok(());
    }
    merge(&mut rows[..mid], left, compare)?;
    merge(&mut rows[mid..], left, compare)?;
    left.clear();
    left.extend_from_slice(&rows[..mid]);
    let mut right = mid;
    let mut out = 0;
    for item in left.drain(..) {
        while right < rows.len() && compare(&item, &rows[right])? == Ordering::Greater {
            rows.swap(out, right);
            right += 1;
            out += 1;
        }
        rows[out] = item;
        out += 1;
    }
    Ok(())
}
