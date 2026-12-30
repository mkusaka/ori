//! An explicit bundle seeds negotiation, never the clone's branch mapping.
use super::{Context, Error, HashKind, Id, Result, receive, transfer};
use crate::bundle::Source;
use crate::effects::download::Download;
use fori_net::endpoint::Endpoint;
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};
use fori_repo::Config;
use std::{
    collections::{BTreeMap, HashMap},
    fs::File,
    io::{BufRead, BufReader, Read, Seek},
    os::unix::ffi::OsStrExt,
    path::Path,
};

mod list;
pub(crate) use list::origin;

pub(super) enum Seed {
    Plain(Vec<Source>),
    Tokens { entries: Vec<(u64, Vec<u8>)>, track: Option<Vec<u8>> },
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
    let mut list = match first {
        Resource::Bundle(source) => return Ok(Seed::Plain(vec![source])),
        Resource::List(list) => list,
    };
    if list.tokens {
        list.entries.retain(|(token, _)| *token > after);
        // Validate every candidate before initialization, but defer GETs until we know the local bases.
        for (_, url) in &list.entries {
            transfer::check_url(config, url)?;
        }
        return Ok(Seed::Tokens { entries: list.entries, track: uri.map(<[u8]>::to_vec) });
    }
    let mut sources = Vec::new();
    let mut bytes = 0;
    for (_, url) in list.entries {
        let Some(source) = child_bundle(config, cwd, &url, dest, &mut bytes)? else { continue };
        sources.push(source);
        if list.any {
            break;
        }
    }
    Ok(Seed::Plain(sources))
}

fn child_bundle(config: &Config, cwd: &Path, url: &[u8], dest: &Path, bytes: &mut u64) -> Result<Option<Source>> {
    let Some(Resource::Bundle(source)) = resource(config, cwd, url, dest, true)? else { return Ok(None) };
    *bytes =
        bytes.saturating_add(source.pack.get_ref().metadata().map_err(|e| Error::io("stat bundle", dest, e))?.len());
    if *bytes > 1 << 30 {
        return Err(Error::invalid("bundle list exceeds download limit"));
    }
    Ok(Some(source))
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
    let path = match Endpoint::parse(uri)? {
        Endpoint::Local(path) | Endpoint::File(path) => cwd.join(path),
        Endpoint::Http | Endpoint::Https => {
            let mut settings = transfer::http::authenticated(config, cwd, uri)?;
            if child {
                // A list member cannot redirect outside the checked origin.
                settings.follow = 0;
            }
            let mut file = Download::bundle()?;
            if file.receive(settings, cwd, uri).is_err() {
                eprintln!("warning: failed to download bundle from URI");
                return Ok(None);
            }
            // A peer can replace the scratch name during the GET. Read the
            // descriptor we wrote, and still check the writer's delayed close.
            let result = file
                .file()
                .try_clone()
                .and_then(|mut input| {
                    input.rewind()?;
                    Ok(input)
                })
                .map_err(|e| Error::io("rewind bundle", file.path(), e))
                .and_then(|input| read_resource(input, uri));
            file.finish()?;
            return result;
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
    use rustix::fs::{Mode, OFlags, open};
    let file = File::from(
        open(&path, OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC, Mode::empty())
            .map_err(|e| Error::io("open bundle", &path, e.into()))?,
    );
    if !file.metadata().map_err(|e| Error::io("stat bundle", &path, e))?.is_file() {
        return Err(Error::invalid("bundle source is not a regular file"));
    }
    read_resource(file, uri)
}

fn read_resource(file: File, uri: &[u8]) -> Result<Option<Resource>> {
    // Limit the header, not the pack. Place the limit above the buffer so
    // read-ahead across the empty line remains available to the receiver.
    let mut pack = BufReader::new(file);
    let mut input = (&mut pack).take(8 << 20);
    let mut header = Vec::new();
    for row in 0..=65536 {
        let start = header.len();
        input.read_until(b'\n', &mut header).map_err(|e| Error::io("read bundle", "input", e))?;
        let line = &header[start..];
        if row == 0 && !matches!(line, b"# v2 git bundle\n" | b"# v3 git bundle\n") {
            if line.trim_ascii_start().starts_with(b"[") {
                input.take(1 << 20).read_to_end(&mut header).map_err(|e| Error::io("read bundle list", "input", e))?;
                if header.len() > 1 << 20 {
                    return Err(Error::invalid("oversized bundle list"));
                }
                return list::parse(uri, &header).map(Resource::List).map(Some);
            }
            eprintln!("error: input is not a bundle");
            return Ok(None);
        }
        if line == b"\n" {
            return Source::from_resource(&header, pack).map(Resource::Bundle).map(Some);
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
    config: &Config,
    cwd: &Path,
) -> Result<Vec<Tips<H>>> {
    let (tips, latest, track) = apply(ctx, seed, refs, store, config, cwd)?;
    if latest != 0
        && let Some(uri) = track
    {
        use crate::config::LocalPair::ReplaceAll;
        crate::config::set_local_checked(
            ctx,
            &[
                ReplaceAll(b"fetch.bundleCreationToken", Some(latest.to_string().as_bytes())),
                ReplaceAll(b"fetch.bundleuri", Some(&uri)),
            ],
        )?;
    }
    Ok(tips)
}

pub(crate) fn update<H: HashKind>(ctx: &Context<'_>) -> Result<()> {
    let config = &ctx.repo.config;
    let Some(uri) = config.get("fetch.bundleuri").filter(|uri| !uri.is_empty()) else { return Ok(()) };
    let after =
        config.get("fetch.bundlecreationtoken").and_then(|v| std::str::from_utf8(v).ok()?.parse().ok()).unwrap_or(0);
    let refs = crate::effects::refs::store::<H>(ctx)?;
    // The list and its children can take minutes. Never adopt a peer's new tip as our expected old value.
    let mut observed = HashMap::new();
    crate::ranges::ref_pages(&*refs, b"refs/bundles/", |page| {
        for row in page.rows() {
            if row.symbolic.is_none() {
                observed.insert(row.name.to_vec(), row.id);
            }
        }
        Ok(())
    })?;
    let Some(seed) = load(config, &ctx.cwd, uri, &ctx.repo.layout.objects_dir, after)? else { return Ok(()) };
    let store = ctx.objects::<H>()?;
    let (tips, latest, _) = apply(ctx, seed, &*refs, &store, config, &ctx.cwd)?;
    publish(ctx, &*refs, &tips, observed)?;
    if latest > after {
        let token = latest.to_string();
        use crate::config::LocalPair::{Check, ReplaceAll};
        // The cursor belongs to the list we fetched. Compare its local URI
        // under the token lock without materializing an inherited setting.
        crate::config::set_local_checked(
            ctx,
            &[Check(b"fetch.bundleURI"), ReplaceAll(b"fetch.bundleCreationToken", Some(token.as_bytes()))],
        )?;
    }
    Ok(())
}

// Verified transactions, completed creation token and optional explicit tracking URI.
type Applied<H> = (Vec<Tips<H>>, u64, Option<Vec<u8>>);

fn apply<H: HashKind>(
    ctx: &Context<'_>,
    seed: Seed,
    refs: &dyn RefStore<H>,
    store: &fori_odb::ObjectStore<H>,
    config: &Config,
    cwd: &Path,
) -> Result<Applied<H>> {
    let mut batches = Vec::new();
    let mut pending = match seed {
        Seed::Plain(sources) => sources,
        Seed::Tokens { entries, track } => {
            // Git bundle-uri.c:fetch_bundles_by_token. Descend only for missing bases,
            // then unwind in dependency order without downloading a member twice.
            let mut pending = Vec::new();
            let mut bytes = 0;
            for (token, url) in entries {
                let Some(source) = child_bundle(config, cwd, &url, &ctx.repo.layout.objects_dir, &mut bytes)? else {
                    continue;
                };
                pending.push((token, source, 0));
                while let Some((token, source, mut next)) = pending.pop() {
                    if source.header.format != H::FORMAT {
                        eprintln!("warning: ignoring bundle with different object format");
                        return Ok((batches, 0, track));
                    }
                    let bases = &source.header.prerequisites;
                    while let Some(hex) = bases.get(next)
                        && store.contains(&Id::parse(hex)?)?
                    {
                        next += 1;
                    }
                    if next < bases.len() {
                        pending.push((token, source, next));
                        break;
                    }
                    let rows = unbundle(ctx, source, refs, store)?;
                    if rows.is_empty() {
                        return Ok((batches, 0, track));
                    }
                    batches.push(rows);
                    if pending.is_empty() {
                        return Ok((batches, token, track));
                    }
                }
            }
            // A usable older base alone does not complete a pending incremental chain.
            if !pending.is_empty() {
                eprintln!("warning: failed to fetch objects from bundle URI");
            }
            return Ok((batches, 0, track));
        }
    };
    let mut tips = BTreeMap::new();
    // Lists without tokens may put a dependent bundle before its base.
    while !pending.is_empty() {
        let before = pending.len();
        let mut deferred = Vec::new();
        for source in pending {
            let mut ready = true;
            for hex in &source.header.prerequisites {
                if source.header.format != H::FORMAT || !store.contains(&Id::parse(hex)?)? {
                    ready = false;
                    break;
                }
            }
            if !ready {
                deferred.push(source);
                continue;
            }
            tips.extend(unbundle(ctx, source, refs, store)?);
        }
        if before == deferred.len() {
            break;
        }
        pending = deferred;
    }
    if !tips.is_empty() {
        batches.push(tips.into_iter().collect());
    }
    Ok((batches, 0, None))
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

// Keep the verified bundle boundaries visible to reftable, even for repeated updates of one name.
pub(super) fn publish<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    batches: &[Tips<H>],
    mut observed: HashMap<Vec<u8>, Id<H>>,
) -> Result<()> {
    for rows in batches {
        let mut changes = edits(rows)?;
        for edit in &mut changes {
            if matches!(refs.read(edit.name)?, Some(fori_refs::Target::Symbolic(_))) {
                return Err(Error::invalid("symbolic bundle reference"));
            }
            edit.expected = transfer::updates::expected(&observed, edit.name.as_bytes());
        }
        crate::effects::refs::publish(ctx, refs, &changes, false)?;
        observed.extend(rows.iter().cloned());
    }
    Ok(())
}

fn edits<H: HashKind>(rows: &Tips<H>) -> Result<Vec<Edit<'_, H>>> {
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
