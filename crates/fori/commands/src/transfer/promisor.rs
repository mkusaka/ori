//! On-demand object retrieval for explicit readers and checkout. A lazy fetch
//! can initialize an absent filter but never replaces one or updates refs or FETCH_HEAD.
use super::{config, open_at_depth, receive, transport_error};
use crate::{Context, effects::refs};
use fori_core::{Error, HashKind, Id, Reason, Result};
use fori_odb::ObjectStore;
use std::os::unix::ffi::OsStrExt;

// Git promisor-remote.c: a default filter independently registers a promisor.
pub(crate) fn configured(config: &fori_repo::Config, name: &str) -> Result<bool> {
    if name.starts_with('/') {
        return Ok(false);
    }
    let enabled = config.boolean(&format!("remote.{name}.promisor"), false)?;
    match config.raw(&format!("remote.{name}.partialclonefilter")) {
        Some(None) => Err(Error::invalid("missing partial clone filter")),
        Some(Some(_)) => Ok(true),
        None => Ok(enabled),
    }
}

pub(crate) fn registered(ctx: &Context<'_>, name: &[u8]) -> Result<bool> {
    if ctx.repo.layout.partial_clone.as_deref() == Some(name) {
        return Ok(true);
    }
    std::str::from_utf8(name).map_or(Ok(false), |s| configured(&ctx.repo.config, s))
}

// Git list-objects-filter-options.c:partial_clone_register. Respect inherited
// values first, then recheck the direct local key under config.lock.
pub(super) fn remember_filter(ctx: &Context<'_>, name: &[u8], value: &[u8]) -> Result<()> {
    let key = [b"remote.", name, b".partialclonefilter"].concat();
    if !ctx.repo.config.entries().any(|(_, k, _)| k == key) {
        crate::config::set_local_with(ctx, &key, Some(value), true)?;
    }
    Ok(())
}

pub(crate) fn literal_url(url: &[u8]) -> bool {
    (url.starts_with(b"./") || url.starts_with(b"../") || url.starts_with(b"/") || absolute_url(url)) && safe_name(url)
}

fn absolute_url(url: &[u8]) -> bool {
    [b"file:///".as_slice(), b"https://", b"http://", b"git://", b"ssh://"].iter().any(|p| url.starts_with(p))
}

fn safe_name(url: &[u8]) -> bool {
    !url.iter().any(|b| b.is_ascii_control() || b"@?#\\\"".contains(b)) && std::str::from_utf8(url).is_ok()
}

fn protected<'a>(config: &'a fori_repo::Config, key: &'a [u8]) -> impl DoubleEndedIterator<Item = &'a [u8]> {
    use fori_repo::Scope;
    config.entries().filter_map(move |(source, name, value)| {
        if name == key && matches!(source.scope, Scope::System | Scope::Global | Scope::Command) { value } else { None }
    })
}

type CloneSettings<'a> = (&'a [u8], &'a mut Vec<(Vec<u8>, Vec<u8>)>);

// Only clone can install new peers, in its still-private configuration. Match exact URLs or a
// literal directory followed by /*, never a wildcard authority or a path with traversal.
pub(crate) fn negotiate(
    config: &fori_repo::Config,
    peer: &mut fori_net::session::Negotiated,
    mut clone: Option<CloneSettings<'_>>,
) -> Result<Option<fori_net::protocol::BlobFilter>> {
    let known = protected(config, b"promisor.acceptfromserver").next_back().is_some_and(|mode| {
        [b"all".as_slice(), b"knownname", b"knownurl"].iter().any(|m| mode.eq_ignore_ascii_case(m))
    });
    let check = protected(config, b"promisor.checkfields").next_back();
    let store = protected(config, b"promisor.storefields").next_back();
    let mut rules = Vec::new();
    if clone.is_some() {
        for raw in protected(config, b"promisor.acceptfromserverurl") {
            let (name, pattern) = if let Some(at) = raw.iter().position(|&c| c == b'=') {
                let name = &raw[..at];
                if name.is_empty() || name.starts_with(b"-") || crate::remote::validate(name).is_err() {
                    if name.iter().all(|b| b.is_ascii_alphanumeric() || b" ._-".contains(b)) {
                        eprintln!(
                            "warning: invalid remote name '{}' before '=' sign in promisor.acceptFromServerUrl",
                            String::from_utf8_lossy(name)
                        );
                    }
                    continue;
                }
                (Some(name), &raw[at + 1..])
            } else {
                (None, raw)
            };
            if let Ok(path) = fori_net::endpoint::decode(pattern) {
                rules.push((name, path));
            }
        }
    }
    if !known && rules.is_empty() {
        return Ok(None);
    }
    let mut offered = Vec::new();
    let mut used = std::collections::HashSet::new();
    peer.accept_promisors(|name, url, filter| {
        if !absolute_url(url)
            || !safe_name(url)
            || name.starts_with('-')
            || crate::remote::validate(name.as_bytes()).is_err()
            || !fori_net::endpoint::Endpoint::parse(url)
                .is_ok_and(|endpoint| matches!(super::allowed(config, endpoint.protocol(), true), Ok(true)))
        {
            return false;
        }
        let current = config.get(&format!("remote.{name}.url"));
        let configured = current == Some(url)
            && protected(config, format!("remote.{name}.url").as_bytes()).next_back() == Some(url)
            && protected(config, format!("remote.{name}.promisor").as_bytes())
                .next_back()
                .is_some_and(|v| matches!(fori_repo::config_boolean(Some(v)), Ok(true)))
            && matches!(config.boolean(&format!("remote.{name}.promisor"), false), Ok(true))
            && config::urls(config, name.as_bytes(), false, false).is_ok_and(|urls| urls.as_slice() == [url]);
        let current_filter = config.get(&format!("remote.{name}.partialclonefilter"));
        if check.is_some_and(|key| {
            !key.eq_ignore_ascii_case(b"partialclonefilter")
                || filter.is_none()
                || filter != current_filter
                || filter != protected(config, format!("remote.{name}.partialclonefilter").as_bytes()).next_back()
        }) {
            return false;
        }
        let rule = rules.iter().find(|(_, path)| {
            let pat = path.as_bytes();
            !url.contains(&b'%')
                && !url.split(|&b| b == b'/').any(|p| matches!(p, b".." | b"."))
                && (pat == url
                    || pat
                        .strip_suffix(b"*")
                        .is_some_and(|p| p.ends_with(b"/") && !p.ends_with(b"://") && url.starts_with(p)))
        });
        if !configured
            && (rule.is_none()
                || current.is_some()
                || !config::urls(config, url, false, true).is_ok_and(|urls| urls.as_slice() == [url]))
            || !known && rule.is_none()
        {
            return false;
        }
        let automatic = filter
            .filter(|v| *v == b"blob:none" || v.starts_with(b"blob:limit="))
            .and_then(|v| receive::blob_filter(v).ok());
        let Some((origin, edits)) = &mut clone else {
            if configured {
                offered.push(automatic);
            }
            return configured;
        };
        let mut local = name.as_bytes().to_vec();
        if !configured {
            let Some((preferred, _)) = rule else { return false };
            let base = preferred.unwrap_or(name.as_bytes());
            let Some(candidate) = (0..100)
                .map(|n| if n == 0 { base.to_vec() } else { [base, b"-", n.to_string().as_bytes()].concat() })
                .find(|candidate| {
                    if candidate == origin || used.contains(candidate) {
                        return false;
                    }
                    let prefix = [b"remote.".as_slice(), candidate, b"."].concat();
                    !config.entries().any(|(_, key, value)| {
                        key.strip_prefix(prefix.as_slice())
                            .is_some_and(|field| field != b"fetch" && !(field == b"url" && value == Some(url)))
                    })
                })
            else {
                return false;
            };
            local = candidate;
            used.insert(local.clone());
            for (suffix, value) in
                [(b".url".as_slice(), url), (b".promisor", b"true"), (b".advertisedas", name.as_bytes())]
            {
                edits.push(([b"remote.".as_slice(), &local, suffix].concat(), value.to_vec()));
            }
        }
        if store.is_some_and(|key| key.eq_ignore_ascii_case(b"partialclonefilter"))
            && let Some(filter) = filter
            && filter != current_filter.unwrap_or_default()
            && receive::blob_filter(filter).is_ok()
        {
            if let Some(old) = current_filter
                && [old, filter].iter().all(|v| v.starts_with(b"blob:") && receive::blob_filter(v).is_ok())
            {
                eprintln!(
                    "warning: Storing new filter from server for remote '{name}': '{}' -> '{}'",
                    String::from_utf8_lossy(old),
                    String::from_utf8_lossy(filter)
                );
            }
            edits.push(([b"remote.".as_slice(), &local, b".partialclonefilter"].concat(), filter.to_vec()));
        }
        offered.push(automatic);
        true
    })
    .map_err(transport_error)?;
    Ok(match offered.as_slice() {
        [one] => *one,
        _ => None,
    })
}

pub(crate) fn automatic(filter: Option<fori_net::protocol::BlobFilter>) -> Result<fori_net::protocol::BlobFilter> {
    filter.ok_or_else(|| Error::invalid("--filter=auto requires one protected promisor with an advertised blob filter"))
}

/// `false` means no pack was installed. All IDs in a successful request
/// are verified before installation. A secondary remote can supply an
/// object absent from the original clone remote, which Git tries last.
pub(crate) fn ensure<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, ids: Vec<Id<H>>) -> Result<bool> {
    Ok(download(ctx, store, ids)?.is_some())
}

/// Collect before opening a connection. A reader may pass repeated IDs or
/// objects already available through an alternate.
pub(crate) fn missing<H: HashKind>(store: &ObjectStore<H>, mut ids: Vec<Id<H>>) -> Result<Vec<Id<H>>> {
    ids.sort_unstable();
    ids.dedup();
    missing_in_order(store, ids)
}

fn missing_in_order<H: HashKind>(store: &ObjectStore<H>, mut ids: Vec<Id<H>>) -> Result<Vec<Id<H>>> {
    let mut present = Vec::new();
    store.probe(&ids, &mut present)?;
    let mut present = present.into_iter();
    ids.retain(|_| !present.next().unwrap_or(false));
    if let Some(first) = ids.first()
        && (std::env::var_os("GIT_QUARANTINE_PATH").is_some()
            || std::env::var_os("GIT_NO_LAZY_FETCH")
                .is_some_and(|v| fori_repo::config_boolean(Some(v.as_bytes())).unwrap_or(true)))
    {
        return Err(Reason::Missing(first.to_string()).into());
    }
    Ok(ids)
}

/// The destination may be a private store with the real store as an
/// alternate. Keep the verified pack alive until the reader publishes it.
pub(crate) fn download<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    ids: Vec<Id<H>>,
) -> Result<Option<fori_odb::ReceivedPack<H>>> {
    download_from(ctx, store, ids, &[])
}

pub(crate) fn next_depth<H: HashKind>(first: Id<H>) -> Result<u8> {
    let depth = std::env::var_os("GIT_INTERNAL_LAZY_FETCH_DEPTH")
        .map_or(0, |s| s.to_str().and_then(|s| s.parse::<u8>().ok()).unwrap_or(u8::MAX));
    if depth >= 5 {
        eprintln!(
            "warning: too many nested lazy fetches ({depth}); is a promisor remote pointing at the repository itself?"
        );
        return Err(Reason::Missing(first.to_string()).into());
    }
    Ok(depth + 1)
}

pub(crate) fn download_from<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    ids: Vec<Id<H>>,
    accepted: &[u8],
) -> Result<Option<fori_odb::ReceivedPack<H>>> {
    // Report the first missing object in traversal order, but send sorted wants.
    let mut ids = missing_in_order(store, ids)?;
    let Some(&first) = ids.first() else { return Ok(None) };
    ids.sort_unstable();
    ids.dedup();
    if ids.len() > 50_000 {
        return Err(Error::unsupported("multiple lazy fetch batches"));
    }
    let config = &ctx.repo.config;
    let layout = &ctx.repo.layout;
    let primary = layout.partial_clone.as_deref();
    let mut remotes = Vec::new();
    for name in config::ordered_names(config) {
        if Some(name) == primary {
            continue;
        }
        let Ok(key) = std::str::from_utf8(name) else { continue };
        if configured(config, key)? {
            remotes.push(name);
        }
    }
    remotes.extend(primary);
    if !accepted.is_empty() {
        let preferred: std::collections::HashSet<_> = accepted.split(|&b| b == b';').collect();
        remotes.sort_by_key(|name| !preferred.contains(name));
    }
    if remotes.is_empty() {
        return Err(Reason::Missing(first.to_string()).into());
    }
    let refs = refs::store::<H>(ctx)?;
    let mut opts = receive::options::<H>(ctx, false)?;
    opts.missing_blobs();
    let depth = next_depth(first)?;
    // Private grep and recursive-fetch stores must not edit the live repository.
    let public = accepted.is_empty() && store.dirs().next() == Some(layout.objects_dir.as_path());
    let mut last = None;
    for name in remotes {
        if name.is_empty() || name.starts_with(b"-") {
            return Err(Error::invalid("invalid promisor remote name"));
        }
        let remote = config::fetch_remote(config, Some(layout), Some(name))?;
        let connect = || {
            let upload = remote.field(config, b".uploadpack")?.last().copied().map(std::ffi::OsStr::from_bytes);
            let peer =
                open_at_depth(config, super::setup_dir(layout, &ctx.cwd), &remote.url, upload, None, Some(depth))?;
            peer.list::<H>(|_| Ok(())).map_err(transport_error)
        };
        let session = fori_core::trace::with_packet_identity("fetch", connect);
        // A primary named by extensions.partialClone can itself be a URL.
        if public && session.is_ok() && safe_name(name) {
            // A config write failure is local, not a reason to contact another peer.
            remember_filter(ctx, name, b"blob:none")?;
        }
        match fori_core::trace::with_packet_identity("fetch", || {
            let session = session?;
            fori_core::trace::number("promisor", "fetch_count", ids.len());
            receive::fetch(&opts, session, None, &*refs, store, ids.iter().copied())
        }) {
            Ok(pack) => return Ok(pack),
            Err(error) if matches!(error.reason(), Reason::Unsupported(_)) => return Err(error),
            Err(error) => last = Some(error),
        }
    }
    let Some(error) = last else { return Ok(None) };
    eprintln!("fatal: {error}");
    Err(Error::invalid(format!("could not fetch {first} from promisor remote")))
}
