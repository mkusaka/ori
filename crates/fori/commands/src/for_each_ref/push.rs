//! Push fields describe configured mappings, even when the tracking ref is gone.
use super::tracking::{FetchMap, Tracking};
use crate::transfer::{
    config,
    refspec::{Mode, Spec},
};
use fori_core::Result;
use fori_repo::{Config, Layout};
use std::collections::BTreeMap;

#[derive(Default)]
struct Branch<'a> {
    remote: Option<&'a [u8]>,
    push: Option<&'a [u8]>,
}

#[derive(Default)]
struct Remote<'a> {
    fetch: FetchMap<'a>,
    push: Option<FetchMap<'a>>,
    mirror: bool,
}

pub(crate) struct Push<'a> {
    config: &'a Config,
    branches: BTreeMap<&'a [u8], Branch<'a>>,
    remotes: BTreeMap<&'a [u8], Remote<'a>>,
    aliases: BTreeMap<&'a [u8], Option<&'a [u8]>>,
    implicit: &'a [u8],
}

impl<'a> Push<'a> {
    pub(crate) fn read(config: &'a Config, layout: &Layout) -> Result<Self> {
        config::check_services(config, Some(layout))?;
        let mut branches = BTreeMap::<_, Branch<'_>>::new();
        let mut remotes = BTreeMap::<_, Remote<'_>>::new();
        for (_, key, value) in config.entries() {
            if let Some(key) = key.strip_prefix(b"branch.") {
                if let Some(name) = key.strip_suffix(b".pushremote") {
                    branches.entry(name).or_default().push = value;
                } else if let Some(name) = key.strip_suffix(b".remote") {
                    branches.entry(name).or_default().remote = value;
                }
                continue;
            }
            let Some(rest) = key.strip_prefix(b"remote.") else { continue };
            let mut parts = rest.rsplitn(2, |&b| b == b'.');
            let (Some(field), Some(name)) = (parts.next(), parts.next()) else { continue };
            let remote = remotes.entry(name).or_default();
            match field {
                b"fetch" => remote.fetch.add(value)?,
                b"mirror" => remote.mirror = config::boolean(key, value)?,
                b"push" => {
                    let map = remote.push.get_or_insert_default();
                    let raw = value.unwrap_or_default();
                    if raw.starts_with(b"^") {
                        map.add(value)?;
                        continue;
                    }
                    // Unlike a fetch source, a push source may be a revision expression.
                    // Only an explicit mapping can supply a tracking destination.
                    let raw = raw.strip_prefix(b"+").unwrap_or(raw);
                    let mut parts = raw.rsplitn(2, |&b| b == b':');
                    // Matching and source-only specs still participate in negative matching.
                    if raw == b":" {
                        map.matching = true;
                    } else {
                        let last = parts.next().unwrap_or_default();
                        let (source, destination) = parts.next().map_or((last, None), |src| (src, Some(last)));
                        map.insert(Spec { source, destination, mode: Mode::Normal });
                    }
                }
                _ => (),
            }
        }
        let implicit = match remotes.first_key_value() {
            Some((&name, _)) if remotes.len() == 1 => name,
            _ => b"origin",
        };
        Ok(Self { config, branches, remotes, aliases: BTreeMap::new(), implicit })
    }

    // Bulk deletion tests the fetch remote's mappings, not the user's default push policy.
    pub(crate) fn published(&self, remote: &[u8], full: &[u8], upstream: &[u8]) -> bool {
        let Some(remote) = self.remotes.get(remote) else { return false };
        let mapped;
        let destination = if let Some(push) = &remote.push {
            let Some(dst) = push.lookup(full) else { return false };
            mapped = dst;
            &mapped
        } else {
            full
        };
        remote.fetch.lookup(destination).as_deref() == Some(upstream)
    }

    pub(super) fn field(
        &mut self,
        branch: &[u8],
        full: &[u8],
        upstream: Option<&Tracking<'_>>,
        arg: &[u8],
    ) -> Result<Option<Vec<u8>>> {
        let settings = self.branches.get(branch);
        let fetch = settings.and_then(|b| b.remote);
        let explicit = settings.and_then(|b| b.push).or_else(|| self.config.get("remote.pushdefault")).or(fetch);
        if arg == b"remotename" {
            return Ok(explicit.map(<[u8]>::to_vec));
        }
        let name = explicit.unwrap_or(self.implicit);
        let remote = self.remotes.get(name);
        let push = remote.and_then(|r| r.push.as_ref());
        let mapped = push.and_then(|map| map.lookup(full));
        if arg == b"remoteref" {
            return Ok(mapped);
        }
        let mut simple = None;
        let dest = if push.is_some() {
            let Some(dst) = &mapped else { return Ok(None) };
            dst.as_slice()
        } else {
            if !remote.is_some_and(|r| r.mirror) {
                match self.config.get("push.default").unwrap_or(b"simple") {
                    b"nothing" => return Ok(None),
                    b"upstream" | b"tracking" => return Ok(upstream.map(|row| row.target.clone())),
                    b"simple" if name == fetch.unwrap_or(self.implicit) => {
                        let Some(row) = upstream else { return Ok(None) };
                        simple = Some(&row.target);
                    }
                    _ => (),
                }
            }
            full
        };
        // A URL can borrow a unique remote's fetch mapping, not its push policy.
        let tracking = if remote.is_some() {
            remote
        } else {
            let alias = match self.aliases.entry(name) {
                std::collections::btree_map::Entry::Occupied(e) => *e.get(),
                std::collections::btree_map::Entry::Vacant(e) => *e.insert(config::push_tracking(self.config, name)?),
            };
            alias.and_then(|alias| self.remotes.get(alias))
        };
        let target = tracking.and_then(|r| r.fetch.lookup(dest));
        Ok(target.filter(|target| simple.is_none_or(|up| up == target)))
    }
}
