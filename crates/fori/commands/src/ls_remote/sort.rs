//! Sort advertised fields without reading object bodies. Resolve local display policy before comparing.
use super::Row;
use crate::revision;
use fori_core::{Error, Format, HashKind, Id, Reason, Result, Sha1, Sha256};
use fori_refs::{Next, Query, RefName, RefPage};
use fori_repo::{Config, Layout};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, hash_map::Entry},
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
    Head,
    Empty,
}

pub(super) struct Key {
    field: Field,
    reverse: bool,
    version: bool,
    right: bool,
    strip: i32,
    short: Option<usize>,
}

impl Key {
    pub(super) fn parse(raw: &[u8], repository: bool) -> Result<Self> {
        let key = raw.strip_prefix(b"-").unwrap_or(raw);
        let version = key.strip_prefix(b"version:").or_else(|| key.strip_prefix(b"v:"));
        let field = version.unwrap_or(key);
        let mut parts = field.strip_prefix(b"*").unwrap_or(field).splitn(2, |&b| b == b':');
        let atom = parts.next().unwrap_or_default();
        let arg = parts.next().unwrap_or_default();
        let object = matches!(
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
                | b"author"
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
            b"objecttype" | b"deltabase" if !arg.is_empty() => {
                return Err(Error::invalid(format!("%({}) does not take arguments", String::from_utf8_lossy(atom))));
            }
            b"objecttype" => Field::Kind,
            b"deltabase" => Field::Base,
            b"objectsize" if arg.is_empty() => Field::Size,
            b"objectsize" if arg == b"disk" => Field::Disk,
            b"raw" if arg == b"size" => Field::Size,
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
            b"flag" | b"worktreepath" => Field::Empty,
            b"upstream" | b"push" | b"HEAD" | b"color" | b"align" | b"end" | b"if" | b"then" | b"else" | b"rest" => {
                return Err(Error::unsupported("ls-remote sort key"));
            }
            _ if object => return Err(Error::unsupported("ls-remote sort key")),
            _ => return Err(Error::invalid(format!("unknown field name: {}", String::from_utf8_lossy(field)))),
        };
        if field.starts_with(b"*") {
            return Err(Error::unsupported("ls-remote sort key"));
        }
        let arg = if matches!(kind, Field::Size | Field::Disk) { &[][..] } else { arg };
        let short = if matches!(kind, Field::Empty) {
            None
        } else if arg == b"short" {
            if !repository {
                return Err(Error::unsupported("ls-remote sort key"));
            }
            Some(0)
        } else if matches!(kind, Field::Object)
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
        } else if !matches!(kind, Field::Object)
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
                String::from_utf8_lossy(atom),
                String::from_utf8_lossy(arg)
            )));
        };
        Ok(Self { field: kind, reverse: raw.starts_with(b"-"), version: version.is_some(), right, strip, short })
    }

    fn name<'a, H: HashKind>(&self, row: &Row<H>, arena: &'a [u8], local: &Local<'a>) -> &'a [u8] {
        let name = match self.field {
            Field::Symref => row.target.as_ref().map_or(&[][..], |range| &arena[range.clone()]),
            Field::Head => return if arena[row.name.clone()] == local.head { b"*" } else { b" " },
            Field::Empty => return b"",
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

#[derive(Default)]
struct Local<'a> {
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
    let automatic = if keys.iter().any(|k| k.field == Field::Object && k.short == Some(0)) {
        store.as_ref().map_or(Ok(7), revision::auto_minimum)?
    } else {
        0
    };
    let mut minimum = H::LEN * 2;
    for key in keys {
        if matches!(key.field, Field::Object)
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
    let ids: Vec<_> = rows.iter().map(|r| r.id).collect();
    let mut widths = vec![0; ids.len()];
    store.abbreviations(&ids, minimum, &mut widths)?;
    for (row, width) in rows.iter_mut().zip(widths) {
        row.width = width;
    }
    Ok(())
}

struct Metadata<H: HashKind> {
    kind: &'static [u8],
    size: u64,
    disk: u64,
    base: Id<H>,
}

// ref-filter populates all requested atoms on first comparison, even secondary keys.
fn sort_objects<H: HashKind>(
    ctx: &crate::Context<'_>,
    keys: &[Key],
    rows: &mut [Row<H>],
    arena: &[u8],
    mut compare: impl FnMut(&Row<H>, &Row<H>, &HashMap<Id<H>, Metadata<H>>) -> Ordering,
) -> Result<()> {
    let header = keys.iter().any(|k| matches!(k.field, Field::Kind | Field::Size));
    let storage = keys.iter().any(|k| matches!(k.field, Field::Disk | Field::Base));
    let local = if ctx.repo.layout.format == H::FORMAT {
        Some((ctx.objects::<H>()?, crate::ranges::display_overrides::<H>(ctx)?))
    } else {
        None
    };
    let read = |row: &Row<H>| -> Result<Metadata<H>> {
        let missing = || {
            Error::invalid(format!(
                "missing object {} for {}",
                row.id,
                String::from_utf8_lossy(&arena[row.name.clone()])
            ))
        };
        let Some((store, replacements)) = &local else { return Err(missing()) };
        let id = replacements.resolve(row.id)?;
        let diagnose = |e: Error| if matches!(e.reason(), Reason::Missing(_)) { missing() } else { e };
        let (kind, size) = if header {
            let (kind, size) = store.header(&id).map_err(diagnose)?;
            (kind.name().as_bytes(), size)
        } else {
            (&[][..], 0)
        };
        let (disk, base) = if storage { store.storage(&id).map_err(diagnose)? } else { (0, Id::null()) };
        Ok(Metadata { kind, size, disk, base })
    };
    let mut cache = HashMap::new();
    merge(rows, &mut Vec::with_capacity(rows.len() / 2), &mut |a, b| {
        for row in [a, b] {
            if let Entry::Vacant(entry) = cache.entry(row.id) {
                entry.insert(read(row)?);
            }
        }
        Ok(compare(a, b, &cache))
    })
}

pub(super) fn apply<H: HashKind>(
    config: &Config,
    ctx: Option<&crate::Context<'_>>,
    keys: &mut [Key],
    rows: &mut [Row<H>],
    arena: &[u8],
) -> Result<()> {
    if keys.is_empty() || rows.len() < 2 {
        return Ok(());
    }
    let mut local = Local::default();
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
        let head = keys.iter().any(|k| matches!(k.field, Field::Head));
        if head || !local.names.is_empty() {
            match layout.format {
                Format::Sha1 => local.resolve::<Sha1>(layout, config, head)?,
                Format::Sha256 => local.resolve::<Sha256>(layout, config, head)?,
            }
        }
        if short(Field::Object) {
            abbreviate(layout, keys, rows)?;
        }
    }
    let mut suffixes = None;
    let mut compare = |a: &Row<H>, b: &Row<H>, cache: &HashMap<Id<H>, Metadata<H>>| {
        // ref-filter.c: the last key is primary. Reverse only that key, not ties.
        for key in keys.iter().rev() {
            let mut bytes = |left: &[u8], right: &[u8]| {
                if key.version && left != right {
                    let suffixes = suffixes.get_or_insert_with(|| super::version_suffixes(config));
                    super::version_with_suffixes(left, right, suffixes)
                } else {
                    left.cmp(right)
                }
            };
            let order = match key.field {
                Field::Kind => bytes(cache[&a.id].kind, cache[&b.id].kind),
                Field::Size | Field::Disk => {
                    let size = |m: &Metadata<H>| if key.field == Field::Disk { m.disk } else { m.size };
                    let (x, y) = (size(&cache[&a.id]), size(&cache[&b.id]));
                    if key.version { bytes(x.to_string().as_bytes(), y.to_string().as_bytes()) } else { x.cmp(&y) }
                }
                Field::Object | Field::Base => {
                    let id = |r: &Row<H>| if key.field == Field::Base { cache[&r.id].base } else { r.id };
                    let (x, y) = (id(a), id(b));
                    if key.short.is_none() && !key.version {
                        x.cmp(&y)
                    } else {
                        let min = key.short.unwrap_or(H::LEN * 2);
                        bytes(&x.hex().as_bytes()[..min.max(a.width)], &y.hex().as_bytes()[..min.max(b.width)])
                    }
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
        && keys.iter().any(|k| matches!(k.field, Field::Kind | Field::Size | Field::Disk | Field::Base))
    {
        return sort_objects(ctx, keys, rows, arena, compare);
    }
    let empty = HashMap::new();
    if keys.iter().any(|key| key.version)
        && (config.raw("versionsort.suffix").is_some() || config.raw("versionsort.prereleasesuffix").is_some())
    {
        merge(rows, &mut Vec::with_capacity(rows.len() / 2), &mut |a, b| Ok(compare(a, b, &empty)))?;
    } else {
        rows.sort_unstable_by(|a, b| compare(a, b, &empty));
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
