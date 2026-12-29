//! An explicit bundle seeds negotiation, never the clone's branch mapping.
use super::{Context, Error, HashKind, Id, Result, receive, transfer};
use crate::bundle::Source;
use crate::effects::download::Download;
use fori_net::endpoint::Endpoint;
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};
use fori_repo::Config;
use std::{
    fs::File,
    io::{BufRead, BufReader, Read},
    os::unix::ffi::OsStrExt,
    path::Path,
};

mod list;
pub(crate) use list::origin;

pub(super) struct Seed {
    sources: Vec<(u64, Source)>,
    track: Option<Vec<u8>>,
}

enum Resource {
    Bundle(Source),
    List(list::List),
}

pub(super) fn prepare(config: &Config, cwd: &Path, uri: &[u8], dest: &Path) -> Result<Option<Seed>> {
    load(config, cwd, uri, dest, 0)
}

fn load(config: &Config, cwd: &Path, uri: &[u8], dest: &Path, after: u64) -> Result<Option<Seed>> {
    let Some(first) = resource(config, cwd, uri, dest, false)? else { return Ok(None) };
    collect(config, cwd, Some(uri), dest, after, first).map(Some)
}

pub(super) fn advertised(config: &Config, cwd: &Path, url: &[u8], dest: &Path, lines: &[Vec<u8>]) -> Result<Seed> {
    // A server response is never a URL to persist in local config.
    let base = [transfer::anonymize(url).as_ref(), b"/"].concat();
    let list = list::advertised(&base, lines)?;
    collect(config, cwd, None, dest, 0, Resource::List(list))
}

fn collect(config: &Config, cwd: &Path, uri: Option<&[u8]>, dest: &Path, after: u64, first: Resource) -> Result<Seed> {
    let mut sources = Vec::new();
    let mut track = None;
    match first {
        Resource::Bundle(source) => sources.push((0, source)),
        Resource::List(list) => {
            if list.tokens {
                track = uri.map(<[u8]>::to_vec);
            }
            let mut bytes = 0u64;
            for (token, url) in list.entries {
                if list.tokens && token <= after {
                    break;
                }
                let Some(Resource::Bundle(source)) = resource(config, cwd, &url, dest, true)? else { continue };
                bytes = bytes.saturating_add(
                    source.pack.get_ref().metadata().map_err(|e| Error::io("stat bundle", dest, e))?.len(),
                );
                if bytes > 1 << 30 {
                    return Err(Error::invalid("bundle list exceeds download limit"));
                }
                sources.push((token, source));
                if list.any {
                    break;
                }
            }
            if list.tokens {
                sources.reverse();
            }
        }
    }
    Ok(Seed { sources, track })
}

fn resource(config: &Config, cwd: &Path, uri: &[u8], dest: &Path, child: bool) -> Result<Option<Resource>> {
    if uri.starts_with(b"http://") || uri.starts_with(b"https://") {
        // Match bundle-uri.c's remote-helper line restrictions even though our IPC is binary.
        if uri.iter().any(|c| c.is_ascii_whitespace()) {
            eprintln!("error: bundle-uri: URI is malformed: invalid whitespace");
            return Ok(None);
        }
        if dest.as_os_str().as_bytes().contains(&b'\n') {
            eprintln!("error: bundle-uri: filename is malformed: newline");
            return Ok(None);
        }
    }
    transfer::check_url(config, uri)?;
    let temp;
    let path = match Endpoint::parse(uri)? {
        Endpoint::Local(path) | Endpoint::File(path) => cwd.join(path),
        Endpoint::Http | Endpoint::Https => {
            let mut settings = transfer::http::authenticated(config, cwd, uri)?;
            if child {
                // A list member cannot redirect outside the checked origin.
                settings.follow = 0;
            }
            temp = {
                let mut file = Download::bundle()?;
                if file.receive(settings, cwd, uri).is_err() {
                    eprintln!("warning: failed to download bundle from URI");
                    return Ok(None);
                }
                file
            };
            temp.path().to_owned()
        }
        // The daemon serves repositories, not loose files. A seed is optional.
        Endpoint::Git(_) => {
            eprintln!("warning: failed to download bundle from URI");
            return Ok(None);
        }
        _ => return Err(Error::unsupported("bundle URI transport")),
    };
    if !path.is_file() {
        eprintln!("warning: failed to download bundle from URI");
        return Ok(None);
    }
    // Cap header scanning independently of the streamed pack. Do not feed
    // an arbitrary HTTP body to the local bundle reader's line parser.
    let file = File::open(&path).map_err(|e| Error::io("open bundle", &path, e))?;
    let mut input = BufReader::new(file.take(8 << 20));
    let mut line = Vec::new();
    for row in 0..=65536 {
        line.clear();
        input.read_until(b'\n', &mut line).map_err(|e| Error::io("read bundle", &path, e))?;
        if row == 0 && !matches!(line.as_slice(), b"# v2 git bundle\n" | b"# v3 git bundle\n") {
            if line.trim_ascii_start().starts_with(b"[") {
                input.take(1 << 20).read_to_end(&mut line).map_err(|e| Error::io("read bundle list", &path, e))?;
                if line.len() > 1 << 20 {
                    return Err(Error::invalid("oversized bundle list"));
                }
                return list::parse(uri, &line).map(Resource::List).map(Some);
            }
            eprintln!("error: input is not a bundle");
            return Ok(None);
        }
        if line == b"\n" {
            return Source::open(&path).map(Resource::Bundle).map(Some);
        }
        if !line.ends_with(b"\n") {
            break;
        }
    }
    Err(Error::invalid("incomplete or oversized bundle header"))
}

pub(super) type Tips<H> = Vec<(Vec<u8>, Id<H>)>;

pub(super) fn install<H: HashKind>(
    ctx: &Context<'_>,
    seed: Seed,
    refs: &dyn RefStore<H>,
    store: &fori_odb::ObjectStore<H>,
) -> Result<Tips<H>> {
    let (tips, latest) = apply(ctx, seed.sources, refs, store)?;
    if let Some(uri) = seed.track.filter(|_| latest != 0) {
        record(ctx, latest)?;
        crate::config::set_local(ctx, b"fetch.bundleuri", Some(&uri))?;
    }
    Ok(tips)
}

fn record(ctx: &Context<'_>, latest: u64) -> Result<()> {
    if latest > 0 {
        crate::config::set_local(ctx, b"fetch.bundleCreationToken", Some(latest.to_string().as_bytes()))?;
    }
    Ok(())
}

pub(crate) fn update<H: HashKind>(ctx: &Context<'_>) -> Result<()> {
    let config = &ctx.repo.config;
    let Some(uri) = config.get("fetch.bundleuri").filter(|uri| !uri.is_empty()) else { return Ok(()) };
    let after =
        config.get("fetch.bundlecreationtoken").and_then(|v| std::str::from_utf8(v).ok()?.parse().ok()).unwrap_or(0);
    let Some(seed) = load(config, &ctx.cwd, uri, &ctx.repo.layout.objects_dir, after)? else { return Ok(()) };
    if seed.sources.is_empty() {
        return Ok(());
    }
    let refs = crate::effects::refs::store::<H>(ctx)?;
    let store = ctx.objects::<H>()?;
    let (tips, latest) = apply(ctx, seed.sources, &*refs, &store)?;
    let mut changes = edits(&tips)?;
    for edit in &mut changes {
        edit.expected = match refs.read(edit.name)? {
            Some(fori_refs::Target::Direct(id, _)) => Expected::Id(id),
            Some(fori_refs::Target::Symbolic(_)) => return Err(Error::invalid("symbolic bundle reference")),
            None => Expected::Missing,
        };
    }
    if !changes.is_empty() {
        crate::effects::refs::publish(ctx, &*refs, &changes, false)?;
    }
    record(ctx, latest)
}

fn apply<H: HashKind>(
    ctx: &Context<'_>,
    mut pending: Vec<(u64, Source)>,
    refs: &dyn RefStore<H>,
    store: &fori_odb::ObjectStore<H>,
) -> Result<(Tips<H>, u64)> {
    let mut tips = std::collections::BTreeMap::new();
    let mut latest = 0;
    // Lists without tokens may put a dependent bundle before its base.
    while !pending.is_empty() {
        let before = pending.len();
        let mut deferred = Vec::new();
        for (token, source) in pending {
            let mut ready = true;
            for hex in &source.header.prerequisites {
                if source.header.format != H::FORMAT || !store.contains(&Id::parse(hex)?)? {
                    ready = false;
                    break;
                }
            }
            if !ready {
                deferred.push((token, source));
                continue;
            }
            let rows = unbundle(ctx, source, refs, store)?;
            if !rows.is_empty() {
                latest = latest.max(token);
            }
            tips.extend(rows);
        }
        if before == deferred.len() {
            break;
        }
        pending = deferred;
    }
    Ok((tips.into_iter().collect(), latest))
}

fn unbundle<H: HashKind>(
    ctx: &Context<'_>,
    source: Source,
    refs: &dyn RefStore<H>,
    store: &fori_odb::ObjectStore<H>,
) -> Result<Tips<H>> {
    if source.header.format != H::FORMAT {
        eprintln!("warning: ignoring bundle with different object format");
        return Ok(Vec::new());
    }
    let mut rows = Vec::new();
    for (name, hex) in &source.header.refs {
        if let Some(rest) = name.strip_prefix(b"refs/") {
            rows.push(([b"refs/bundles/".as_slice(), rest].concat(), Id::<H>::parse(hex)?));
        }
    }
    for (name, _) in &rows {
        RefName::qualified(name)?;
    }
    let options = receive::options::<H>(ctx, true)?;
    let session = transfer::source::Download::Bundle(source);
    if let Err(err) = receive::fetch(&options, session, None, refs, store, rows.iter().map(|(_, id)| *id)) {
        if let fori_core::Reason::Missing(hex) = err.reason()
            && let Some((name, _)) = rows.iter().find(|(_, id)| id.hex().as_str() == hex)
        {
            // Git refs: missing target diagnostic.
            eprintln!("error: trying to write ref '{}' with nonexistent object {hex}", String::from_utf8_lossy(name));
        } else {
            let detail = match err.reason() {
                fori_core::Reason::Corrupt(key) if key != "nulInHeader" => {
                    fori_odb::Inspection::<H>::diagnostic(&err, &[])
                }
                _ => err.to_string(),
            };
            eprintln!("warning: cannot unbundle: {detail}");
        }
        return Ok(Vec::new());
    }
    Ok(rows)
}

pub(super) fn edits<H: HashKind>(rows: &Tips<H>) -> Result<Vec<Edit<'_, H>>> {
    rows.iter()
        .map(|(name, id)| {
            Ok(Edit {
                name: RefName::qualified(name)?,
                change: Change::Set(*id),
                expected: Expected::Missing,
                follow: Follow::NoDeref,
                message: b"",
            })
        })
        .collect()
}
