//! Tracking keys compare local branch configuration, not the advertised tips.
use super::{Field, Key, Row};
use crate::{Context, for_each_ref::tracking, ranges, revision, transfer};
use fori_core::{HashKind, Result};
use fori_refs::RefName;
use fori_repo::Config;
use std::collections::{HashMap, hash_map::Entry};

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
pub(super) struct Remote {
    push: bool,
    detail: Detail,
}

#[derive(Clone, Copy, Hash, Eq, PartialEq)]
enum Detail {
    Target,
    Name,
    Ref,
    Track { short: bool, bracket: bool },
}

impl Remote {
    pub(super) fn target(push: bool) -> Self {
        Self { push, detail: Detail::Target }
    }

    pub(super) fn parse(push: bool, arg: &[u8]) -> (Self, &[u8]) {
        let mut detail = Detail::Target;
        let bracket = !arg.split(|&b| b == b',').any(|part| part == b"nobracket");
        for part in arg.split(|&b| b == b',') {
            detail = match part {
                b"remotename" => Detail::Name,
                b"remoteref" => Detail::Ref,
                b"track" | b"trackshort" => Detail::Track { short: part == b"trackshort", bracket },
                b"nobracket" => continue,
                // ref-filter parses the whole argument as a refname modifier.
                _ => return (Self::target(push), arg),
            };
        }
        (Self { push, detail }, &[])
    }
}

// Index the mappings once, rather than scanning config for each advertised head.
#[derive(Default)]
struct Push<'a> {
    remotes: HashMap<&'a [u8], &'a [u8]>,
    overrides: HashMap<&'a [u8], &'a [u8]>,
    default: Option<&'a [u8]>,
    implicit: &'a [u8],
    maps: HashMap<&'a [u8], Mappings<'a>>,
}

#[derive(Default)]
struct Mappings<'a> {
    push: Option<tracking::FetchMap<'a>>,
    fetch: tracking::FetchMap<'a>,
    mirror: bool,
}

impl<'a> Push<'a> {
    fn read(cfg: &'a Config, requested: Option<&[u8]>) -> Result<Self> {
        let mut names = transfer::config::ordered_names(cfg);
        // A literal repository argument also occupies a remote slot.
        let implicit = match (names.next(), names.next()) {
            (Some(name), None) if requested.is_none_or(|r| r == name) => name,
            _ => b"origin",
        };
        let mut result = Self { implicit, default: cfg.get("remote.pushdefault"), ..Self::default() };
        for (_, key, value) in cfg.entries() {
            let Some(key) = key.strip_prefix(b"branch.") else { continue };
            let Some(value) = value else { continue };
            if let Some(branch) = key.strip_suffix(b".remote") {
                result.remotes.insert(branch, value);
            } else if let Some(branch) = key.strip_suffix(b".pushremote") {
                result.overrides.insert(branch, value);
            }
        }
        for (remote, raw) in cfg.remote_fields(b".push") {
            result.maps.entry(remote).or_default().push.get_or_insert_default().add(raw)?;
        }
        for (remote, raw) in cfg.remote_fields(b".fetch") {
            result.maps.entry(remote).or_default().fetch.add(raw)?;
        }
        for (remote, raw) in cfg.remote_fields(b".mirror") {
            result.maps.entry(remote).or_default().mirror = fori_repo::config_boolean(raw)?;
        }
        Ok(result)
    }

    fn value(&self, branch: &[u8], name: &[u8], detail: Detail, upstream: Option<&[u8]>) -> Option<Vec<u8>> {
        let fetch = self.remotes.get(branch).copied();
        let push = self.overrides.get(branch).copied().or(self.default).or(fetch);
        if detail == Detail::Name {
            return push.map(<[u8]>::to_vec);
        }
        let remote = push.unwrap_or(self.implicit);
        let maps = self.maps.get(remote)?;
        if detail == Detail::Ref {
            return maps.push.as_ref()?.lookup(name);
        }
        if let Some(specs) = &maps.push {
            return maps.fetch.lookup(&specs.lookup(name)?);
        }
        // ls-remote uses the simple policy, not the push command's configured default.
        let target = maps.fetch.lookup(name)?;
        (maps.mirror || remote != fetch.unwrap_or(self.implicit) || upstream == Some(&target)).then_some(target)
    }
}

pub(super) type Values<'a> = HashMap<(&'a [u8], Remote), Vec<u8>>;

pub(super) fn collect<'a, H: HashKind, R: HashKind>(
    ctx: &Context<'_>,
    keys: &[Key],
    rows: &[Row<R>],
    arena: &'a [u8],
    requested: Option<&[u8]>,
) -> Result<Values<'a>> {
    let mut fields = Vec::new();
    for key in keys {
        if let Field::Remote(field) = key.field
            && !fields.contains(&field)
        {
            fields.push(field);
        }
    }
    let cfg = &ctx.repo.config;
    let refs = revision::display_refs::<H>(&ctx.repo.layout)?;
    let records = tracking::read_with(cfg, &*refs)?;
    let push = fields.iter().any(|f| f.push).then(|| Push::read(cfg, requested)).transpose()?;
    let walk = fields.iter().any(|f| matches!(f.detail, Detail::Track { .. }));
    let store = walk.then(|| ctx.objects::<H>()).transpose()?;
    let mut history = store.as_ref().map(|store| ranges::history(ctx, store)).transpose()?;
    let mut scratch = Vec::new();
    let mut pairs = HashMap::new();
    let mut values = Values::new();
    for row in rows {
        let advertised = &arena[row.name.clone()];
        let head;
        let name = if advertised == b"refs/heads/HEAD" {
            head = refs.resolve_for_display(RefName::new(b"HEAD")?)?;
            &head.name[..]
        } else {
            advertised
        };
        let Some(branch) = name.strip_prefix(b"refs/heads/") else { continue };
        let record = tracking::find(&records, branch).filter(|t| !t.target.is_empty());
        for &field in &fields {
            let mut value = if field.push {
                let upstream = record.map(|t| t.target.as_slice());
                let Some(value) = push.as_ref().and_then(|p| p.value(branch, name, field.detail, upstream)) else {
                    continue;
                };
                value
            } else {
                let Some(record) = record else { continue };
                match field.detail {
                    Detail::Name => record.remote.to_vec(),
                    Detail::Ref => record.merge.to_vec(),
                    _ => record.target.clone(),
                }
            };
            if let (Detail::Track { short, bracket }, Some(store), Some(history)) = (field.detail, &store, &mut history)
            {
                let mut commit = |name| -> Result<_> {
                    let Some(id) = tracking::target_id(&*refs, name)? else { return Ok(None) };
                    ranges::peel(store, id, &mut scratch)
                };
                let counts = if let (Some(base), Some(tip)) = (commit(&value)?, commit(name)?) {
                    Some(match pairs.entry((tip, base)) {
                        Entry::Occupied(e) => *e.get(),
                        Entry::Vacant(e) => *e.insert(history.ahead_behind(tip, base)?),
                    })
                } else {
                    None
                };
                value.clear();
                tracking::write_counts(&mut value, counts, short, bracket)?;
            }
            values.insert((advertised, field), value);
        }
    }
    Ok(values)
}
