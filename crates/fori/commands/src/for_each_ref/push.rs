//! Push fields describe configured mappings, even when the tracking ref is gone.
use super::tracking::{FetchMap, Tracking};
use crate::transfer::{
    config,
    refspec::{Mode, Spec},
};
use fori_core::{Error, Result};
use fori_repo::{Config, Layout};
use std::collections::BTreeMap;

// A fresh pass is required under the branch locks, including the remote defaults.
pub(crate) struct Selectors<'a> {
    mappings: Push<'a>,
    initial: Option<&'a [u8]>,
    destinations: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl<'a> Selectors<'a> {
    pub(crate) fn read(repo: &'a fori_repo::Repository) -> Result<Self> {
        let mappings = Push::read(&repo.config, &repo.layout)?;
        Ok(Self { initial: mappings.implicit, mappings, destinations: BTreeMap::new() })
    }

    // After comparing configuration under lock, reuse its index without
    // repeating diagnostics. Never reuse resolved names or operand order.
    pub(crate) fn restart(&mut self) {
        self.mappings.implicit = self.initial;
        self.destinations.clear();
    }

    // check-ref-format initializes remote configuration, not git_default_config.
    pub(crate) fn for_validation(repo: &'a fori_repo::Repository) -> Result<Self> {
        let mut pass = Self::read(repo)?;
        pass.mappings.policy = b"simple";
        Ok(pass)
    }

    pub(crate) fn register(&mut self, remote: &'a [u8]) {
        self.mappings.register(remote);
    }

    pub(crate) fn target<'b>(&mut self, branch: &[u8], upstream: impl FnOnce() -> Result<&'b [u8]>) -> Result<&[u8]> {
        use std::collections::btree_map::Entry;
        Ok(match self.destinations.entry(branch.to_vec()) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(self.mappings.selector(branch, upstream)?),
        })
    }
}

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
    policy: &'a [u8],
    branches: BTreeMap<&'a [u8], Branch<'a>>,
    remotes: BTreeMap<&'a [u8], Remote<'a>>,
    aliases: BTreeMap<&'a [u8], Option<&'a [u8]>>,
    implicit: Option<&'a [u8]>,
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
            None => None,
            Some((&name, _)) if remotes.len() == 1 => Some(name),
            _ => Some(b"origin".as_slice()),
        };
        let policy = config.get("push.default").unwrap_or(b"simple");
        Ok(Self { config, policy, branches, remotes, aliases: BTreeMap::new(), implicit })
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
        self.resolve(branch, full, Some(arg), || Ok(upstream.map(|row| row.target.as_slice())))
    }

    // Git registers previously unnamed remotes (including '.') as selectors
    // encounter them. The second distinct remote ends the sole-remote default.
    fn register(&mut self, name: &'a [u8]) {
        self.implicit = Some(match self.implicit {
            Some(prior) if prior != name => b"origin",
            _ => name,
        });
    }

    fn selector<'b>(&mut self, branch: &[u8], upstream: impl FnOnce() -> Result<&'b [u8]>) -> Result<Vec<u8>> {
        let full = [b"refs/heads/".as_slice(), branch].concat();
        self.resolve(branch, &full, None, || upstream().map(Some))?
            .ok_or_else(|| Error::invalid("missing push destination"))
    }

    // Display fields leave unresolved destinations blank. Branch selectors must
    // diagnose the reason, and consult the upstream only if the policy needs it.
    fn resolve<'b>(
        &mut self,
        branch: &[u8],
        full: &[u8],
        field: Option<&[u8]>,
        upstream: impl FnOnce() -> Result<Option<&'b [u8]>>,
    ) -> Result<Option<Vec<u8>>> {
        let settings = self.branches.get(branch);
        let fetch = settings.and_then(|b| b.remote);
        let explicit = settings.and_then(|b| b.push).or_else(|| self.config.get("remote.pushdefault")).or(fetch);
        if field == Some(b"remotename") {
            return Ok(explicit.map(<[u8]>::to_vec));
        }
        let name = explicit.or(self.implicit).unwrap_or(b"origin");
        if field.is_none() {
            self.register(name);
        }
        let remote = self.remotes.get(name);
        let push = remote.and_then(|r| r.push.as_ref());
        let mapped = push.and_then(|map| map.lookup(full));
        if field == Some(b"remoteref") {
            return Ok(mapped);
        }
        let mut simple = None;
        let dest = if push.is_some() {
            let Some(dst) = &mapped else {
                if field.is_some() {
                    return Ok(None);
                }
                return Err(Error::invalid(format!(
                    "push refspecs for '{}' do not include '{}'",
                    String::from_utf8_lossy(name),
                    String::from_utf8_lossy(branch)
                )));
            };
            dst.as_slice()
        } else {
            if !remote.is_some_and(|r| r.mirror) {
                match self.policy {
                    b"nothing" if field.is_none() => {
                        return Err(Error::invalid("push has no destination (push.default is 'nothing')"));
                    }
                    b"nothing" => return Ok(None),
                    b"upstream" | b"tracking" => return Ok(upstream()?.map(<[u8]>::to_vec)),
                    b"simple" if name == fetch.or(self.implicit).unwrap_or(b"origin") => {
                        let Some(target) = upstream()? else { return Ok(None) };
                        simple = Some(target);
                    }
                    _ => (),
                }
            }
            full
        };
        // A URL can borrow a unique remote's fetch mapping, not its push policy.
        let tracking = if remote.is_some() {
            name
        } else {
            let alias = match self.aliases.entry(name) {
                std::collections::btree_map::Entry::Occupied(e) => *e.get(),
                std::collections::btree_map::Entry::Vacant(e) => *e.insert(config::push_tracking(self.config, name)?),
            };
            alias.unwrap_or(name)
        };
        let target = self.remotes.get(tracking).and_then(|r| r.fetch.lookup(dest));
        if field.is_none() {
            let Some(target) = &target else {
                return Err(Error::invalid(format!(
                    "push destination '{}' on remote '{}' has no local tracking branch",
                    String::from_utf8_lossy(dest),
                    String::from_utf8_lossy(tracking)
                )));
            };
            if simple.is_some_and(|up| up != target) {
                return Err(Error::invalid("cannot resolve 'simple' push to a single destination"));
            }
        }
        Ok(target.filter(|target| simple.is_none_or(|up| up == target)))
    }
}
