//! On-demand object retrieval for explicit readers and checkout. Do not
//! update refs, FETCH_HEAD, or the configured filter for a lazy request.
use super::{config, open_at_depth, receive, transport_error};
use crate::{Context, effects::refs};
use fori_core::{Error, HashKind, Id, Reason, Result};
use fori_odb::ObjectStore;
use std::os::unix::ffi::OsStrExt;

/// `false` means no pack was installed. All IDs in a successful request
/// are verified before installation. A secondary remote can supply an
/// object absent from the original clone remote, which Git tries last.
pub(crate) fn ensure<H: HashKind>(ctx: &Context<'_>, store: &ObjectStore<H>, ids: Vec<Id<H>>) -> Result<bool> {
    Ok(download(ctx, store, ids)?.is_some())
}

/// Collect before opening a connection. A reader may pass repeated IDs or
/// objects already available through an alternate.
pub(crate) fn missing<H: HashKind>(store: &ObjectStore<H>, mut ids: Vec<Id<H>>) -> Result<Vec<Id<H>>> {
    if ids.is_empty() {
        return Ok(ids);
    }
    ids.sort_unstable();
    ids.dedup();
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

pub(crate) fn download_from<H: HashKind>(
    ctx: &Context<'_>,
    store: &ObjectStore<H>,
    ids: Vec<Id<H>>,
    accepted: &[u8],
) -> Result<Option<fori_odb::ReceivedPack<H>>> {
    let ids = missing(store, ids)?;
    let Some(&first) = ids.first() else { return Ok(None) };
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
        if config.boolean(&format!("remote.{key}.promisor"), false)? {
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
    let depth = std::env::var_os("GIT_INTERNAL_LAZY_FETCH_DEPTH")
        .map_or(0, |s| s.to_str().and_then(|s| s.parse::<u8>().ok()).unwrap_or(u8::MAX));
    if depth >= 5 {
        eprintln!(
            "warning: too many nested lazy fetches ({depth}); is a promisor remote pointing at the repository itself?"
        );
        return Err(Reason::Missing(first.to_string()).into());
    }
    let mut last = None;
    for name in remotes {
        if name.is_empty() || name.starts_with(b"-") {
            return Err(Error::invalid("invalid promisor remote name"));
        }
        let remote = config::fetch_remote(config, Some(layout), Some(name))?;
        let attempt = || {
            let upload = remote.field(config, b".uploadpack")?.last().copied().map(std::ffi::OsStr::from_bytes);
            let peer = open_at_depth(
                config,
                layout.worktree.as_deref().unwrap_or(&ctx.cwd),
                &remote.url,
                upload,
                None,
                Some(depth + 1),
            )?;
            let session = peer.list::<H>(|_| Ok(())).map_err(transport_error)?;
            fori_core::trace::number("promisor", "fetch_count", ids.len());
            receive::fetch(&opts, session, None, &*refs, store, ids.iter().copied())
        };
        match fori_core::trace::with_packet_identity("fetch", attempt) {
            Ok(pack) => return Ok(pack),
            Err(error) if matches!(error.reason(), Reason::Unsupported(_)) => return Err(error),
            Err(error) => last = Some((name, error)),
        }
    }
    let Some((name, error)) = last else { return Ok(None) };
    eprintln!("fatal: {error}");
    Err(Error::invalid(format!("could not fetch {first} from promisor remote '{}'", String::from_utf8_lossy(name))))
}
