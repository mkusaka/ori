pub(crate) mod legacy;
use crate::revision;
use fori_core::{Error, Format, Result, Sha1, Sha256};
use fori_repo::{Config, Layout};
use std::{collections::BTreeSet, ffi::OsStr, os::unix::ffi::OsStrExt};

pub(crate) fn names(config: &Config) -> BTreeSet<&[u8]> {
    ordered_names(config).collect()
}

pub(crate) fn ordered_names(config: &Config) -> impl Iterator<Item = &[u8]> {
    let mut seen = BTreeSet::new();
    config
        .entries()
        .filter_map(|(_, key, _)| {
            let mut fields = key.strip_prefix(b"remote.")?.rsplitn(2, |&c| c == b'.');
            fields.next()?;
            fields.next().filter(|n| !n.is_empty())
        })
        .filter(move |name| seen.insert(*name))
}

pub(crate) fn rewrite(config: &Config, url: &[u8], suffix: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut best = None;
    for (_, key, value) in config.entries() {
        let Some(base) = key.strip_prefix(b"url.").and_then(|k| k.strip_suffix(suffix)) else { continue };
        let from = value.ok_or_else(|| Error::invalid("URL rewrite without a value"))?;
        if let Some(rest) = url.strip_prefix(from)
            && best.is_none_or(|(_, tail): (&[u8], &[u8])| rest.len() < tail.len())
        {
            best = Some((base, rest));
        }
    }
    Ok(best.map(|(base, rest)| [base, rest].concat()))
}

fn values<'a>(config: &'a Config, name: &[u8], field: &[u8]) -> Result<Vec<&'a [u8]>> {
    let key = [b"remote.", name, field].concat();
    let mut urls = Vec::new();
    for (_, k, value) in config.entries() {
        if k == key {
            match value {
                None => return Err(Error::invalid("remote URL without a value")),
                Some(b"") => urls.clear(),
                Some(url) => urls.push(url),
            }
        }
    }
    Ok(urls)
}

fn ordinary_url(config: &Config, raw: &[u8]) -> Result<Vec<u8>> {
    Ok(rewrite(config, raw, b".insteadof")?.unwrap_or_else(|| raw.to_vec()))
}

// Git remote.c:add_pushurl_alias builds a separate list. If any aliases
// survive, unmatched fetch URLs are not additional push destinations.
fn push_aliases<'a>(config: &Config, raw: impl IntoIterator<Item = &'a [u8]>, push: &mut Vec<Vec<u8>>) -> Result<()> {
    for url in raw {
        if let Some(alias) = rewrite(config, url, b".pushinsteadof")? {
            if alias.is_empty() {
                push.clear();
            } else {
                push.push(alias);
            }
        }
    }
    Ok(())
}

fn configured_push(config: &Config, name: &[u8]) -> Result<Vec<Vec<u8>>> {
    values(config, name, b".pushurl")?.into_iter().map(|url| ordinary_url(config, url)).collect()
}

pub(crate) fn urls(config: &Config, name: &[u8], push: bool, literal_fallback: bool) -> Result<Vec<Vec<u8>>> {
    let mut raw = values(config, name, b".url")?;
    let literal = raw.is_empty() && literal_fallback;
    if literal {
        raw.push(name);
    }
    if push {
        let mut destinations = configured_push(config, name)?;
        // Explicit push URLs suppress aliases of configured URLs, not the
        // literal URL added later by remote.c:remotes_remote_get_1.
        if destinations.is_empty() || literal {
            push_aliases(config, raw.iter().copied(), &mut destinations)?;
        }
        if !destinations.is_empty() {
            return Ok(destinations);
        }
    }
    raw.into_iter().map(|url| ordinary_url(config, url)).collect()
}

// Git applies insteadOf before treating an empty result as a reset. Walk
// backwards to the last reset without retaining every expansion for fetch.
fn legacy_fetch_rev<'a>(config: &'a Config, legacy: &'a legacy::Legacy) -> impl Iterator<Item = Result<Vec<u8>>> + 'a {
    legacy
        .urls
        .iter()
        .rev()
        .map(|url| ordinary_url(config, url))
        .take_while(|url| !matches!(url, Ok(v) if v.is_empty()))
}

/// Git remote.c:repo_remote_for_push_tracking. A URL is not a named
/// remote for transport or leases. Only the local tracking update can
/// borrow the mapping of a unique matching configured push destination.
pub(crate) fn push_tracking<'a>(config: &'a Config, name: &[u8]) -> Result<Option<&'a [u8]>> {
    if let Some(named) = ordered_names(config).find(|candidate| *candidate == name) {
        return Ok(Some(named));
    }
    let destinations = urls(config, name, true, true)?;
    let [url] = destinations.as_slice() else { return Ok(None) };
    let mut found = None;
    for candidate in ordered_names(config) {
        if urls(config, candidate, true, false)?.contains(url) {
            if found.is_some() {
                return Ok(None);
            }
            found = Some(candidate);
        }
    }
    Ok(found)
}

pub(crate) struct Remote<'a> {
    pub name: &'a [u8],
    pub url: Vec<u8>,
    pub merge: Vec<&'a [u8]>,
    pub has_merge: bool,
    legacy: Option<legacy::Legacy>,
}

impl<'r> Remote<'r> {
    pub(crate) fn new(name: &'r [u8], url: Vec<u8>) -> Self {
        Self { name, url, merge: Vec::new(), has_merge: false, legacy: None }
    }

    pub(crate) fn is_legacy(&self) -> bool {
        self.legacy.is_some()
    }

    pub(crate) fn configured(&self, config: &Config) -> bool {
        self.legacy.is_some() || ordered_names(config).any(|name| name == self.name)
    }

    pub(crate) fn alias_fetch<'a>(&self, config: &'a Config) -> Result<Vec<&'a [u8]>> {
        if self.legacy.is_none()
            && let Some(alias) = push_tracking(config, self.name)?
            && alias != self.name
        {
            return values(config, alias, b".fetch");
        }
        Ok(Vec::new())
    }

    pub(crate) fn has_fetch_url(&self, config: &Config, destination: &[u8]) -> Result<bool> {
        if self.url == destination {
            return Ok(true);
        }
        if let Some(legacy) = &self.legacy {
            for url in legacy_fetch_rev(config, legacy) {
                if url? == destination {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        Ok(self.fetch_urls(config)?.iter().any(|url| url == destination))
    }

    pub(crate) fn fetch_urls(&self, config: &Config) -> Result<Vec<Vec<u8>>> {
        let Some(legacy) = &self.legacy else { return urls(config, self.name, false, true) };
        let mut urls = legacy_fetch_rev(config, legacy).collect::<Result<Vec<_>>>()?;
        urls.reverse();
        Ok(urls)
    }

    pub(crate) fn push_urls(&self, config: &Config) -> Result<Vec<Vec<u8>>> {
        let Some(legacy) = &self.legacy else { return urls(config, self.name, true, true) };
        // Legacy files are read after alias_all_urls, so their push aliases
        // append even when config already supplied a push URL.
        let mut destinations = configured_push(config, self.name)?;
        push_aliases(config, legacy.urls.iter().map(Vec::as_slice), &mut destinations)?;
        if destinations.is_empty() { self.fetch_urls(config) } else { Ok(destinations) }
    }

    // Service commands are first-wins strings, not resettable URL lists.
    pub(crate) fn service<'a>(&self, config: &'a Config, field: &[u8]) -> Result<Option<&'a OsStr>> {
        let key = [b"remote.", self.name, field].concat();
        match config.entries().find(|(_, k, _)| *k == key) {
            None => Ok(None),
            Some((_, _, None | Some(b""))) => {
                Err(Error::invalid(format!("empty service command for '{}'", String::from_utf8_lossy(&key))))
            }
            Some((_, _, Some(value))) => Ok(Some(OsStr::from_bytes(value))),
        }
    }

    pub(crate) fn field<'a>(&'a self, config: &'a Config, field: &[u8]) -> Result<Vec<&'a [u8]>> {
        let mut result = values(config, self.name, field)?;
        if let Some(legacy) = &self.legacy {
            match field {
                b".fetch" => result.extend(legacy.fetch.iter().map(Vec::as_slice)),
                b".push" => result.extend(legacy.push.iter().map(Vec::as_slice)),
                _ => (),
            }
        }
        Ok(result)
    }
}

pub(crate) fn vcs_url(config: &Config, name: &[u8], url: &[u8]) -> Result<Option<Vec<u8>>> {
    let key = [b"remote.".as_slice(), name, b".vcs"].concat();
    let Some((source, _, value)) = config.entries().rev().find(|(_, k, _)| *k == key) else { return Ok(None) };
    let vcs = value.ok_or_else(|| Error::invalid("missing helper name"))?;
    if !matches!(source.scope, fori_repo::Scope::System | fori_repo::Scope::Global | fori_repo::Scope::Command) {
        return Err(Error::unsupported("remote.*.vcs requires protected configuration"));
    }
    // remove_ext_force strips a doubled first colon even when the prefix isn't a scheme.
    let prefix = url.split(|&b| b == b':').next().unwrap_or_default();
    let forced = url[prefix.len()..].strip_prefix(b"::");
    let address = [vcs, b"::", forced.unwrap_or(url)].concat();
    use fori_net::endpoint::Endpoint;
    if !matches!(Endpoint::parse_user(&address)?, Endpoint::Helper { name, .. } if name.as_bytes() == vcs) {
        return Err(Error::invalid("invalid helper name"));
    }
    // transport_get lets an explicit scheme::address select its own helper and protocol policy.
    if forced.is_some()
        && prefix.first().is_some_and(u8::is_ascii_alphanumeric)
        && prefix.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return Ok(None);
    }
    Ok(Some(address))
}

pub(crate) fn fetch_url(config: &Config, layout: Option<&Layout>, requested: Option<&[u8]>) -> Result<Vec<u8>> {
    Ok(fetch_remote(config, layout, requested)?.url)
}

pub(crate) fn fetch_remote<'a>(
    config: &'a Config,
    layout: Option<&Layout>,
    requested: Option<&'a [u8]>,
) -> Result<Remote<'a>> {
    optional_remote(config, layout, requested)?.ok_or_else(|| Error::invalid("no remote configured"))
}

pub(crate) fn set_upstream(ctx: &crate::Context<'_>, branch: &[u8], remote: &[u8], source: &[u8]) -> Result<()> {
    with_upstream(&ctx.repo.config, branch, remote, source, |pairs| crate::config::set_local_checked(ctx, pairs))
}

/// Prepare one branch.c tracking update. Fetch and clone have different lock and cleanup rules.
pub(crate) fn with_upstream(
    config: &Config,
    branch: &[u8],
    remote: &[u8],
    source: &[u8],
    publish: impl FnOnce(&[crate::config::LocalPair<'_>]) -> Result<()>,
) -> Result<()> {
    use crate::config::LocalPair::{Append, Check, Single};
    let key = |suffix: &[u8]| [b"branch.".as_slice(), branch, suffix].concat();
    let origin = key(b".remote");
    let merge = key(b".merge");
    let rebase = key(b".rebase");
    // Don't bind this branch to a remote that was redirected during transfer.
    let field = |suffix: &[u8]| [b"remote.".as_slice(), remote, suffix].concat();
    let url = field(b".url");
    let mapping = field(b".fetch");
    let vcs = field(b".vcs");
    // branch.c unsets a single merge value, then appends even when duplicate keys warned.
    let mut changes = vec![
        Check(b"branch.autosetuprebase"),
        Check(&url),
        Check(&mapping),
        Check(&vcs),
        Single(&origin, Some(remote)),
        Single(&merge, None),
        Append(&merge, source),
    ];
    if matches!(config.get("branch.autosetuprebase"), Some(b"remote" | b"always")) {
        changes.push(Single(&rebase, Some(b"true")));
    }
    publish(&changes)
}

// git_default_config validates these even when no upstream is being installed.
pub(crate) fn check_branch_default(source: &fori_repo::Source, key: &[u8], value: Option<&[u8]>) -> Result<()> {
    match (key, value) {
        (b"branch.autosetupmerge", Some(b"always" | b"simple" | b"inherit")) => return Ok(()),
        (b"branch.autosetupmerge", _) => return boolean(key, value).map(|_| ()),
        (b"branch.autosetuprebase", Some(b"never" | b"local" | b"remote" | b"always")) => return Ok(()),
        (b"push.default", Some(b"nothing" | b"matching" | b"simple" | b"upstream" | b"tracking" | b"current")) => {
            return Ok(());
        }
        (b"branch.autosetuprebase" | b"push.default", None) => {
            eprintln!("error: missing value for '{}'", String::from_utf8_lossy(key))
        }
        (b"branch.autosetuprebase", _) => eprintln!("error: malformed value for branch.autosetuprebase"),
        (b"push.default", Some(raw)) => {
            eprintln!("error: malformed value for push.default: {}", String::from_utf8_lossy(raw));
            eprintln!("error: must be one of nothing, matching, simple, upstream or current");
        }
        _ => return Ok(()),
    }
    let key = String::from_utf8_lossy(key);
    let origin = if source.scope == fori_repo::Scope::Command { "command-line config" } else { "config" };
    Err(Error::invalid(format!("unable to parse '{key}' from {origin}")))
}

pub(crate) fn boolean(key: &[u8], value: Option<&[u8]>) -> Result<bool> {
    fori_repo::config_boolean(value).map_err(|_| {
        Error::invalid(format!(
            "bad boolean config value '{}' for '{}'",
            String::from_utf8_lossy(value.unwrap_or_default()),
            String::from_utf8_lossy(key)
        ))
    })
}

// Git remote.c stores both spellings in one flag. Explicit --multiple ignores it.
pub(crate) fn fetch_all_names(config: &Config) -> Result<Vec<&[u8]>> {
    let mut skipped = BTreeSet::new();
    for (_, key, value) in config.entries() {
        let Some(rest) = key.strip_prefix(b"remote.") else { continue };
        let Some(name) = rest.strip_suffix(b".skipfetchall").or_else(|| rest.strip_suffix(b".skipdefaultupdate"))
        else {
            continue;
        };
        if boolean(key, value)? {
            skipped.insert(name);
        } else {
            skipped.remove(name);
        }
    }
    Ok(ordered_names(config).filter(|name| !skipped.contains(name)).collect())
}

fn check_mapping(layout: Option<&Layout>, field: &[u8], raw: &[u8]) -> Result<()> {
    let result = match (field, layout) {
        (b"push", Some(layout)) => super::refspec::check_push_in(raw, Some(layout.format)),
        (b"push", None) => super::refspec::check_push(raw),
        _ => super::refspec::Spec::fetch_in(raw, layout.map(|l| l.format)).map(|_| ()),
    };
    result.map_err(|_| super::refspec::invalid(raw))
}

// Report declarations during remote resolution, including --get-url and
// command-line overrides. Opening another connection must not repeat them.
pub(crate) fn check_services(config: &Config, layout: Option<&Layout>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for (i, (source, key, value)) in config.entries().enumerate() {
        // Parse the first and last separator only: subsection names can contain dots.
        let mut parts = key.splitn(2, |&b| b == b'.');
        let (Some(section), Some(rest)) = (parts.next(), parts.next()) else { continue };
        let mut parts = rest.rsplitn(2, |&b| b == b'.');
        let field = parts.next().unwrap_or_default();
        let service = match (section, parts.next(), field) {
            (b"remote", None, b"pushdefault") => false,
            (b"url", Some(_), b"insteadof" | b"pushinsteadof") => false,
            (_, None | Some(b""), _) => continue,
            (b"branch", _, b"remote" | b"pushremote" | b"merge") => false,
            (b"remote", _, b"fetch" | b"push") => {
                if let Some(raw) = value {
                    check_mapping(layout, field, raw)?;
                    continue;
                }
                false
            }
            (b"remote", _, b"mirror" | b"skipdefaultupdate" | b"skipfetchall" | b"prune" | b"prunetags") => {
                boolean(key, value)?;
                continue;
            }
            (b"remote", _, b"tagopt") => {
                if value.is_none() {
                    eprintln!("warning: missing value for '{}'", String::from_utf8_lossy(key));
                }
                continue;
            }
            (b"remote", _, b"uploadpack" | b"receivepack") => true,
            (
                b"remote",
                _,
                b"url"
                | b"pushurl"
                | b"proxy"
                | b"proxyauthmethod"
                | b"vcs"
                | b"serveroption"
                | b"negotiationrestrict"
                | b"negotiationinclude",
            ) => false,
            _ => continue,
        };
        if value.is_none() {
            // A rewrite subsection can contain URL credentials or a query.
            let key = if section == b"url" && key.iter().any(|c| matches!(c, b'@' | b'?')) {
                format!("url.<redacted>.{}", String::from_utf8_lossy(field)).into()
            } else {
                String::from_utf8_lossy(key)
            };
            eprintln!("error: missing value for '{key}'");
            if let (Some(path), Some(line)) = (&source.file, config.entry_line(i)) {
                let path = layout
                    .and_then(|l| l.worktree.as_ref())
                    .and_then(|root| path.strip_prefix(root).ok())
                    .unwrap_or(path);
                return Err(Error::invalid(format!(
                    "bad config variable '{key}' in file '{}' at line {line}",
                    path.display()
                )));
            }
            return Err(Error::invalid(format!("unable to parse '{key}' from command-line config")));
        }
        if service && !seen.insert(key) {
            eprintln!("error: more than one {} given, using the first", String::from_utf8_lossy(field));
        }
    }
    Ok(())
}

pub(crate) fn optional_remote<'a>(
    config: &'a Config,
    layout: Option<&Layout>,
    requested: Option<&'a [u8]>,
) -> Result<Option<Remote<'a>>> {
    check_services(config, layout)?;
    let Some(layout) = layout else { return remote_for_head(config, None, requested) };
    validated_remote(config, layout, requested)
}

// The command has already checked all remote declarations once at dispatch.
pub(crate) fn validated_remote<'a>(
    config: &'a Config,
    layout: &Layout,
    requested: Option<&'a [u8]>,
) -> Result<Option<Remote<'a>>> {
    let head = match layout.format {
        Format::Sha1 => revision::head::<Sha1>(layout)?.name,
        Format::Sha256 => revision::head::<Sha256>(layout)?.name,
    };
    remote_for_head(config, Some((layout, &head)), requested)
}

pub(crate) fn remote_for_head<'a>(
    config: &'a Config,
    local: Option<(&Layout, &[u8])>,
    requested: Option<&'a [u8]>,
) -> Result<Option<Remote<'a>>> {
    let mut branch_remote = None;
    let mut merge = Vec::new();
    let mut has_merge = false;
    if let Some((_, head)) = local
        && let Some(branch) = head.strip_prefix(b"refs/heads/")
    {
        let key = [b"branch.", branch, b".remote"].concat();
        if let Some((_, _, value)) = config.entries().rev().find(|(_, k, _)| *k == key) {
            branch_remote = Some(value.ok_or_else(|| Error::invalid("branch remote without a value"))?);
            // A tracking branch suppresses the implicit first-refspec
            // merge candidate even when fetching a different remote.
            let key = [b"branch.", branch, b".merge"].concat();
            for (_, k, v) in config.entries() {
                if k == key {
                    has_merge = true;
                    if requested.is_none() || requested == branch_remote {
                        merge.push(v.ok_or_else(|| Error::invalid("branch merge without a value"))?);
                    }
                }
            }
        }
    }
    let name = requested.or(branch_remote);
    let remote = name.unwrap_or_else(|| {
        let remotes = names(config);
        if remotes.len() == 1 { remotes.first().copied().unwrap_or(b"origin") } else { b"origin" }
    });
    for (_, key, value) in config.entries() {
        let Some(suffix) = key.strip_prefix(b"remote.").and_then(|k| k.strip_prefix(remote)) else { continue };
        let Some(raw) = value else { continue };
        if matches!(suffix, b".push" | b".fetch") {
            check_mapping(local.map(|(layout, _)| layout), &suffix[1..], raw)?;
        }
    }
    if let Some((layout, _)) = local
        && values(config, remote, b".url")?.is_empty()
        && let Some(legacy) = legacy::read(layout, config, remote)?
    {
        // Do not fall back to a directory named like a legacy peer after a reset.
        let url = legacy_fetch_rev(config, &legacy)
            .try_fold(None, |_, url| url.map(Some))?
            .ok_or_else(|| Error::unsupported("legacy remote without a remaining URL"))?;
        return Ok(Some(Remote { name: remote, url, merge, has_merge, legacy: Some(legacy) }));
    }
    let vcs = vcs_url(config, remote, remote)?.is_some();
    // Validate all declarations and resets, but expand only the selected fetch URL.
    let first = values(config, remote, b".url")?.into_iter().next();
    let raw = first.or_else(|| (name.is_some() || vcs).then_some(remote));
    let url = raw.map(|url| ordinary_url(config, url)).transpose()?;
    Ok(url.map(|url| Remote { name: remote, url, merge, has_merge, legacy: None }))
}
