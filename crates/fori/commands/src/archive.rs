mod formats;
mod remote;
mod tar;
mod zip;
use crate::{Context, ExitStatus, Standalone, output_error, pretty, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, RepoPath, Result, Sha1, Sha256};
use fori_diff::{Item, TreeIter};
use fori_history::{Commit, Peel, peel};
use fori_odb::ObjectStore;
use fori_repo::{Attribute, Attributes};
use std::{
    ffi::{OsStr, OsString},
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    process::Command,
};

struct Entry<H: HashKind> {
    id: Id<H>,
    mode: u32,
    binary: Option<bool>,
    stream_size: Option<u64>,
    name: Vec<u8>,
    data: Vec<u8>,
}
pub(crate) fn diagnostics_zip(files: Vec<(Vec<u8>, Vec<u8>)>) -> Result<Vec<u8>> {
    let entries: Vec<_> = files
        .into_iter()
        .map(|(name, data)| Entry {
            id: Id::<Sha1>::null(),
            mode: 0o100644,
            binary: None,
            stream_size: None,
            name,
            data,
        })
        .collect();
    let stamp = u64::try_from(jiff::Timestamp::now().as_second()).map_err(|_| Error::invalid("archive time"))?;
    zip::encode(&entries, None, stamp, 6)
}

#[derive(Default, PartialEq, Clone, Copy)]
enum Kind {
    #[default]
    Tar,
    Gzip,
    Zip,
}
enum Extra<'a> {
    File(&'a [u8], &'a [u8]),
    Virtual(Vec<u8>, &'a [u8]),
}

struct Options<'a> {
    extra: Vec<Extra<'a>>,
    worktree: bool,
    filter: Option<Vec<u8>>,
    kind: Kind,
    mask: u32,
    prefix: &'a [u8],
    output: Option<&'a OsStr>,
    level: i32,
    paths: Vec<OsString>,
    time: Option<u64>,
    verbose: bool,
}

fn virtual_file<'a>(prefix: &[u8], spec: &'a [u8]) -> Result<Extra<'a>> {
    let bad = |reason: &str| Error::invalid(format!("{reason}: '{}'", String::from_utf8_lossy(spec)));
    let mut name = Vec::new();
    let tail = if spec.starts_with(b"\"") {
        fori_core::unquote_into(spec, &mut name).ok_or_else(|| bad("unclosed quote"))?
    } else {
        let colon = spec.iter().position(|&c| c == b':').ok_or_else(|| bad("missing colon"))?;
        let (path, tail) = spec.split_at(colon);
        name.extend_from_slice(path);
        tail
    };
    let content = tail.strip_prefix(b":").ok_or_else(|| bad("missing colon"))?;
    if name.is_empty() {
        return Err(bad("empty file name"));
    }
    RepoPath::new(&name)?;
    Ok(Extra::Virtual([prefix, &name].concat(), content))
}

fn extra_metadata(ctx: &Context<'_>, file: &[u8]) -> Result<std::fs::Metadata> {
    let display = || {
        let prefix = if file.starts_with(b"/") { &[][..] } else { ctx.repo.layout.prefix.as_slice() };
        [prefix, file].concat()
    };
    let meta = ctx
        .cwd
        .join(OsStr::from_bytes(file))
        .metadata()
        .map_err(|_| Error::invalid(format!("File not found: {}", String::from_utf8_lossy(&display()))))?;
    if !meta.is_file() {
        return Err(Error::invalid(format!("Not a regular file: {}", String::from_utf8_lossy(&display()))));
    }
    Ok(meta)
}

pub(crate) fn standalone(ctx: &mut Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if remote::requested(args) {
        return remote::run(&ctx.config, None, &ctx.cwd, ctx.out, args);
    }
    if matches!(args,[s] if s=="--list"||s=="-l") {
        formats::Formats::read(&ctx.config)?.list(ctx.out)
    } else {
        Err(Error::unsupported("archive outside repository"))
    }
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    if remote::requested(args) {
        return remote::run(&ctx.repo.config, Some(&ctx.repo), &ctx.cwd, ctx.out, args);
    }
    let formats = formats::Formats::read(&ctx.repo.config)?;
    let mut opts = Options {
        kind: Kind::Tar,
        mask: 0o002,
        extra: Vec::new(),
        worktree: false,
        filter: None,
        level: -1,
        prefix: b"",
        output: None,
        paths: Vec::new(),
        time: None,
        verbose: false,
    };
    let mut listing = false;
    let mut fmt = None;
    let mut tree = None;
    let mut time = None;
    const LONG: &[&[u8]] = &[
        b"--format",
        b"--prefix",
        b"--add-file",
        b"--add-virtual-file",
        b"--output",
        b"--worktree-attributes",
        b"--verbose",
        b"--list",
        b"--mtime",
        b"--remote",
        b"--exec",
    ];
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (word, value) = crate::options::long_spelling(arg.as_bytes(), LONG)?;
        if value.is_some()
            && (matches!(word, b"--list" | b"--verbose" | b"--worktree-attributes") || word.starts_with(b"--no-"))
        {
            let name = word.strip_prefix(b"--").unwrap_or(word);
            return name
                .strip_prefix(b"no-")
                .map_or_else(|| crate::options::no_value(name, true), |name| crate::options::no_value(name, false));
        }
        match word {
            b"--list" | b"-l" => listing = true,
            b"--no-list" => listing = false,
            b"-v" | b"--verbose" => opts.verbose = true,
            b"--no-verbose" => opts.verbose = false,
            b"--no-format" => fmt = None,
            b"--no-prefix" => opts.prefix = b"",
            b"--" | b"--end-of-options" => {
                if tree.is_none() {
                    tree = args.next().map(|arg| arg.as_bytes());
                }
                opts.paths.extend(args.cloned());
                break;
            }
            [b'-', b'o', path @ ..] if !path.is_empty() => opts.output = Some(OsStr::from_bytes(path)),
            b"-o" | b"--output" => {
                opts.output = Some(OsStr::from_bytes(
                    value
                        .or_else(|| args.next().map(|arg| arg.as_bytes()))
                        .ok_or_else(|| Error::invalid("missing archive path"))?,
                ))
            }
            b"--worktree-attributes" => opts.worktree = true,
            b"--no-worktree-attributes" => opts.worktree = false,
            b"--no-add-file" | b"--no-add-virtual-file" => opts.extra.clear(),
            b"--add-file" | b"--add-virtual-file" => {
                let value = value
                    .or_else(|| args.next().map(|arg| arg.as_bytes()))
                    .ok_or_else(|| Error::invalid("missing archive file"))?;
                opts.extra.push(if word == b"--add-file" {
                    Extra::File(opts.prefix, value)
                } else {
                    virtual_file(&ctx.repo.layout.prefix, value)?
                });
            }
            b"--prefix" => {
                opts.prefix = value
                    .or_else(|| args.next().map(|arg| arg.as_bytes()))
                    .ok_or_else(|| Error::invalid("missing prefix"))?
            }
            b"--format" => {
                fmt = Some(
                    value
                        .or_else(|| args.next().map(|arg| arg.as_bytes()))
                        .ok_or_else(|| Error::invalid("missing archive format"))?,
                )
            }
            [b'-', n @ b'0'..=b'9'] => opts.level = i32::from(*n - b'0'),
            b"--mtime" => {
                time = Some(mtime(
                    value
                        .or_else(|| args.next().map(|arg| arg.as_bytes()))
                        .ok_or_else(|| Error::invalid("missing archive time"))?,
                )?);
            }
            b"--exec" => {
                // Only remote archive launches a service; this local flag is inert.
                value
                    .or_else(|| args.next().map(|arg| arg.as_bytes()))
                    .ok_or_else(|| Error::invalid("missing archive executable"))?;
            }
            [b'-', ..] => return Err(Error::unsupported("archive option")),
            name if tree.is_none() => tree = Some(name),
            _ => opts.paths.push(arg.clone()),
        }
    }
    if listing {
        for extra in &opts.extra {
            if let Extra::File(_, file) = extra {
                extra_metadata(ctx, file)?;
            }
        }
        if let Some(arg) = tree {
            return Err(Error::invalid(format!("extra command line parameter '{}'", String::from_utf8_lossy(arg))));
        }
        if let Some(path) = opts.output {
            return formats.list_file(&ctx.cwd.join(path));
        }
        return formats.list(ctx.out);
    }
    let Some(tree) = tree else {
        return Ok(ExitStatus::Usage);
    };
    formats.select(fmt, &mut opts)?;
    if let Some((timestamp, date_only)) = time {
        if date_only && (!matches!(opts.kind, Kind::Tar) || opts.filter.is_some()) {
            return Err(Error::unsupported("archive date-only timestamp outside tar"));
        }
        opts.time = Some(timestamp);
    }
    if !opts.prefix.is_empty() {
        RepoPath::new(opts.prefix.strip_suffix(b"/").unwrap_or(opts.prefix))?;
    }
    match ctx.repo.layout.format {
        Format::Sha1 => generate::<Sha1>(ctx, tree, opts),
        Format::Sha256 => generate::<Sha256>(ctx, tree, opts),
    }
}
fn generate<H: HashKind>(ctx: &mut Context<'_>, name: &[u8], opts: Options<'_>) -> Result<ExitStatus> {
    // As in Git, an archive does not hash packed bodies again.
    let mut objects = ctx.display_objects::<H>()?;
    // The archive already retains all selected bodies until preflight succeeds.
    objects.limit_delta_cache(8 << 20);
    objects.reuse_display_bodies();
    let rev = revision::resolve::<H>(ctx, name).map_err(|error| {
        if revision::is_missing(&error) {
            Error::invalid(format!("not a valid object name: {}", String::from_utf8_lossy(name)))
        } else {
            error
        }
    })?;
    let mut raw = Vec::new();
    let (id, kind) = peel(&objects, rev.id, Peel::Tags, &mut raw)?;
    let mut origin = None;
    let (tree, time) = match kind {
        ObjectKind::Tree => (
            id,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| Error::invalid("invalid current time"))?
                .as_secs(),
        ),
        ObjectKind::Commit => {
            objects.read(&id, &mut raw)?;
            let commit = Commit::<H>::parse(&raw)?;
            let tree = commit.tree;
            let time = commit.time;
            origin = Some(pretty::Entry {
                id,
                commit,
                raw: &raw,
                encoding: None,
                store: &objects,
                minimum: revision::minimum(&ctx.repo.config, &objects)?,
                width: None,
                refs: b"",
                notes: b"",
            });
            (tree, time)
        }
        _ => return Err(Error::invalid("not a tree")),
    };
    let time = opts.time.unwrap_or(time);
    let commit = origin.as_ref().map(|entry| entry.id);
    let mut filtered = Vec::new();
    // Attributes can exclude entire subtrees. Stage missing metadata first,
    // then request only selected blobs, without publishing on a later refusal.
    let partial = crate::submodule::children::partial(&ctx.repo);
    let mut staged = None;
    let mut downloads = Vec::new();
    let mut entries = loop {
        let mut wants = Vec::new();
        filtered.clear();
        let store = staged.as_ref().unwrap_or(&objects);
        match collect(ctx, store, tree, &opts, origin.as_ref(), &mut filtered, &mut wants) {
            Ok(entries) if wants.is_empty() => break entries,
            Ok(_) => (),
            Err(err) if partial => {
                let fori_core::Reason::Missing(hex) = err.reason() else { return Err(err) };
                wants.push(Id::parse(hex.as_bytes())?);
            }
            Err(err) => return Err(err),
        }
        let store = match &mut staged {
            Some(store) => store,
            None => staged.insert(ctx.objects::<H>()?),
        };
        downloads.push(crate::grep::Download::stage(ctx, store, wants)?);
    };
    for extra in &opts.extra {
        let (name, mode, data) = match *extra {
            Extra::File(prefix, file) => {
                use rustix::fs::{Mode, OFlags, open};
                let path = ctx.cwd.join(OsStr::from_bytes(file));
                let meta = extra_metadata(ctx, file)?;
                let base = path.file_name().ok_or_else(|| Error::invalid("missing archive filename"))?;
                let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
                let fd =
                    open(&path, flags, Mode::empty()).map_err(|e| Error::io("open archive file", &path, e.into()))?;
                let mut input = std::fs::File::from(fd);
                let opened = input.metadata().map_err(|e| Error::io("stat archive file", &path, e))?;
                if !opened.is_file() || (opened.dev(), opened.ino()) != (meta.dev(), meta.ino()) {
                    return Err(Error::invalid("archive input changed"));
                }
                let mut data = Vec::new();
                input.read_to_end(&mut data).map_err(|e| Error::io("read archive file", &path, e))?;
                ([prefix, base.as_bytes()].concat(), if opened.mode() & 0o100 != 0 { 0o100755 } else { 0o100644 }, data)
            }
            Extra::Virtual(ref name, data) => (name.clone(), 0o100644, data.to_vec()),
        };
        RepoPath::new(&name)?;
        entries.push(Entry { id: Id::null(), mode, binary: None, stream_size: None, name, data });
    }
    // Filters are observable. Finish attribute/pathspec preflight for the
    // entire tree before starting the first process or opening the output.
    if !filtered.is_empty() {
        if ctx.repo.layout.worktree.is_none() || opts.kind == Kind::Zip {
            return Err(Error::unsupported("filtered bare or ZIP archive"));
        }
        ctx.repo.policies()?;
        let treeish = id.hex();
        let mut filters = fori_work::SmudgeFilters::default();
        for (position, driver) in filtered {
            let entry = entries.get_mut(position).ok_or_else(|| Error::corrupt("archive filter position"))?;
            let path = entry.name.strip_prefix(opts.prefix).ok_or_else(|| Error::corrupt("archive prefix"))?;
            let blob = entry.id.hex();
            let meta = fori_work::FilterMeta {
                reference: rev.name.as_deref(),
                treeish: Some(treeish.as_bytes()),
                blob: Some(blob.as_bytes()),
            };
            filters.apply(&ctx.repo, &driver, path, meta, &mut entry.data)?;
        }
    }
    let output = match opts.kind {
        Kind::Zip => zip::encode(&entries, commit, time, opts.level)?,
        Kind::Tar => {
            let mut reader = objects.reader();
            let limit = if opts.output.is_none() && opts.filter.is_none() && !opts.verbose && !partial {
                1 << 20
            } else {
                usize::MAX
            };
            tar::encode_with(&entries, commit, time, opts.mask, limit, |prefix, body| {
                if let Some((id, expected)) = body {
                    reader.display(id, &mut ctx.out, |out, kind, size| {
                        if kind != ObjectKind::Blob || size != expected {
                            return Err(Error::corrupt("archive blob header changed"));
                        }
                        out.write_all(prefix).map_err(output_error)
                    })
                } else {
                    ctx.out.write_all(prefix).map_err(output_error)
                }
            })?
        }
        Kind::Gzip => zip::gzip(&tar::encode(&entries, commit, time, opts.mask)?, opts.level)?,
    };
    let output = if let Some(mut script) = opts.filter {
        if opts.level >= 0 {
            script.extend_from_slice(format!(" -{}", opts.level).as_bytes());
        }
        let mut cmd = Command::new("/bin/sh");
        cmd.current_dir(&ctx.cwd).arg("-c").arg(OsStr::from_bytes(&script));
        fori_core::child::prepare_path(&mut cmd);
        let result = fori_core::child::capture(cmd, &output)?;
        std::io::stderr().write_all(&result.stderr).map_err(output_error)?;
        if !result.status.success() {
            return Err(Error::invalid("archive filter failed"));
        }
        result.stdout
    } else {
        output
    };
    for download in downloads {
        download.install(ctx)?;
    }
    if opts.verbose {
        for e in &entries {
            std::io::stderr()
                .write_all(&e.name)
                .and_then(|_| std::io::stderr().write_all(b"\n"))
                .map_err(output_error)?;
        }
    }
    if let Some(path) = opts.output {
        let path = ctx.cwd.join(path);
        let mut file = std::fs::File::create(&path).map_err(|e| Error::io("create archive", &path, e))?;
        file.write_all(&output).map_err(|e| Error::io("write archive", &path, e))?;
        fori_core::close(file).map_err(|e| Error::io("close archive", path, e))?;
    } else {
        ctx.out.write_all(&output).map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}
fn mtime(raw: &[u8]) -> Result<(u64, bool)> {
    let unsupported = || Error::unsupported("archive date expression");
    if let Some(seconds) = raw.strip_prefix(b"@")
        && seconds.iter().all(u8::is_ascii_digit)
    {
        // Without an explicit zone, approxidate reads short numbers as
        // civil date components, not as seconds since the epoch.
        let value = revision::number(seconds)? as u64;
        return match value {
            0..=99_999_999 => Err(unsupported()),
            100_000_000..=4_102_444_799 => Ok((value, false)),
            _ => Ok((0, false)),
        };
    }
    let raw = std::str::from_utf8(raw).map_err(|_| unsupported())?;
    if matches!(raw.as_bytes(), [_, _, _, _, b'-', _, _, b'-', _, _])
        && let Ok(day) = raw.parse::<jiff::civil::Date>()
    {
        // A date without a clock inherits the current UTC time of day.
        let now = std::env::var("GIT_TEST_DATE_NOW")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or_else(|| jiff::Timestamp::now().as_second());
        let midnight = day.at(0, 0, 0, 0).to_zoned_datetime(jiff::tz::TimeZone::UTC).map_err(|_| unsupported())?;
        return Ok((u64::try_from(midnight.timestamp().as_second() + now.rem_euclid(86_400)).unwrap_or(0), true));
    }
    let date = fori_repo::parse_date(raw).map_err(|_| unsupported())?;
    date.split_once(' ').and_then(|(s, _)| s.parse().ok()).map(|time| (time, false)).ok_or_else(unsupported)
}
fn collect<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    root: Id<H>,
    opts: &Options<'_>,
    origin: Option<&pretty::Entry<'_, H>>,
    filtered: &mut Vec<(usize, Vec<u8>)>,
    wants: &mut Vec<Id<H>>,
) -> Result<Vec<Entry<H>>> {
    let mut out = Vec::new();
    let mut todo = vec![Some((Vec::new(), Item { mode: 0o040000, id: root }))];
    let config = &ctx.repo.config;
    let prefix = ctx.repo.layout.prefix.as_slice();
    let cwd = prefix.strip_suffix(b"/").unwrap_or(prefix);
    let paths = config.pathspec(prefix, &opts.paths)?;
    let conversion = &ctx.repo.policies()?.conversion;
    let mut scratch = Vec::new();
    let mut found = paths.exclusions();
    let mut attrs = Attributes::open(&ctx.repo)?;
    let index = (opts.worktree && ctx.repo.layout.worktree.is_some())
        .then(|| crate::stage::Snapshot::<H>::read(&ctx.repo.layout.index_file))
        .transpose()?;
    let mut cleaner = index
        .as_ref()
        .map(|index| {
            fori_work::Cleaner::with_blobs(&ctx.repo, &index.index, |id, buf| objects.read(id, buf).map(|_| ()))
        })
        .transpose()?;
    // Only plain stdout can consume a blob incrementally. File output,
    // custom compressors and staged downloads must finish preflight first.
    let stream = opts.kind == Kind::Tar
        && opts.output.is_none()
        && opts.filter.is_none()
        && !opts.verbose
        && !crate::submodule::children::partial(&ctx.repo);
    let threshold = u64::try_from(config.integer("core.bigfilethreshold", 512 << 20)?)
        .map_err(|_| Error::invalid("invalid big file threshold"))?;
    let mut described = false;
    let mut reader = objects.reader();
    let replacements = crate::ranges::replacements(ctx)?;
    let mut tree = Vec::new();
    let mut attribute_data = Vec::new();
    let limit = usize::try_from(config.integer("core.maxtreedepth", 2048)?)
        .map_err(|_| Error::invalid("invalid maximum tree depth"))?;
    let mut directories = Vec::new();
    // Blobs are only listed by the walk, then read in one batch.
    let mut blobs = Vec::new();
    let mut recipes = Vec::new();
    let mut blob_sizes = [None; 256];
    while let Some(event) = todo.pop() {
        let Some((path, item)) = event else {
            attrs.pop();
            if let Some(has_leaf) = directories.pop()
                && let Some(parent) = directories.last_mut()
            {
                if has_leaf {
                    *parent = true;
                } else {
                    out.pop();
                }
            }
            continue;
        };
        let dir = matches!(item.mode, 0o040000 | 0o160000);
        let relative = if cwd.is_empty() {
            Some(path.as_slice())
        } else if path == cwd {
            Some(b"".as_slice())
        } else {
            path.strip_prefix(cwd).and_then(|tail| tail.strip_prefix(b"/"))
        };
        let ancestor = item.mode == 0o040000
            && (path.is_empty() || cwd.strip_prefix(path.as_slice()).is_some_and(|s| s.starts_with(b"/")));
        if relative.is_none() && !ancestor && opts.paths.is_empty() {
            continue;
        }
        let mut recipe = None;
        let mut substitute = false;
        let mut external = false;
        let mut binary = None;
        if !path.is_empty() {
            RepoPath::new(&path)?;
            let a = match &mut cleaner {
                // The archived tree may have directories the worktree lacks.
                Some(cleaner) => cleaner.indexed_path_attributes(&path, dir)?,
                None => attrs.query(&path, dir),
            };
            let gitlink = item.mode == 0o160000;
            paths.mark_matches_entry(&path, gitlink, Some(&a), &mut found)?;
            if item.mode != 0o040000 {
                if !paths.matches_entry(&path, gitlink, Some(&a))? {
                    continue;
                }
                if relative.is_none() {
                    if paths.only_negative() {
                        continue;
                    }
                    return Err(Error::invalid("pathspec matches files outside the current directory"));
                }
            }
            // Git flushes queued directories before checking export-ignore on a leaf.
            if item.mode != 0o040000
                && let Some(parent) = directories.last_mut()
            {
                *parent = true;
            }
            if matches!(a.get(b"export-ignore"), Attribute::Set) {
                continue;
            }
            if opts.kind == Kind::Zip && !dir {
                binary = match a.get(b"diff") {
                    Attribute::Set => Some(false),
                    Attribute::Unset => Some(true),
                    Attribute::Value(driver) => {
                        let key = [b"diff.".as_slice(), driver, b".binary"].concat();
                        config
                            .entries()
                            .rev()
                            .find(|(_, k, _)| *k == key)
                            .map(|(_, _, value)| fori_repo::config_boolean(value))
                            .transpose()?
                    }
                    Attribute::Unspecified => None,
                };
            }
            substitute = matches!(a.get(b"export-subst"), Attribute::Set);
            if item.mode & 0o170000 == 0o100000
                && let Attribute::Value(driver) = a.get(b"filter")
            {
                if substitute {
                    return Err(Error::unsupported("archive filter with export-subst"));
                }
                external = true;
                filtered.push((out.len(), driver.to_vec()));
            }
            if item.mode & 0o170000 == 0o100000 {
                recipe = fori_work::checkout::Smudge::select(&a, conversion)?;
            }
        }
        let data = Vec::new();
        let mut stream_size = None;
        if item.mode == 0o040000 {
            if directories.len() > limit {
                if !opts.worktree {
                    eprintln!("error: exceeded maximum allowed tree depth");
                    return Err(Error::invalid(format!("failed to unpack tree object {root}")));
                }
                return Err(Error::invalid("exceeded maximum allowed tree depth"));
            }
            directories.push(relative.is_none_or(<[u8]>::is_empty));
            if reader.read(&replacements.resolve(item.id)?, &mut tree)? != ObjectKind::Tree {
                return Err(Error::corrupt("expected archive tree"));
            }
            todo.push(None);
            let start = todo.len();
            attribute_data.clear();
            for child in TreeIter::<H>::new(&tree) {
                let child = child?;
                if child.name == b".gitattributes"
                    && matches!(child.item.mode, 0o100644 | 0o100755)
                    && reader.read(&child.item.id, &mut attribute_data)? != ObjectKind::Blob
                {
                    return Err(Error::corrupt("expected attributes blob"));
                }
                let mut joined = path.clone();
                if !joined.is_empty() {
                    joined.push(b'/');
                }
                joined.extend_from_slice(child.name);
                todo.push(Some((joined, child.item)));
            }
            attrs.push(&path, &attribute_data);
            if let Some(children) = todo.get_mut(start..) {
                children.reverse();
            }
        } else if !dir {
            if stream && matches!(item.mode, 0o100644 | 0o100755) && recipe.is_none() && !substitute && !external {
                let cached = &mut blob_sizes[usize::from(item.id.as_bytes()[0])];
                let size = if let Some((_, size)) = cached.filter(|(id, _)| *id == item.id) {
                    Some(size)
                } else if let (ObjectKind::Blob, size) = reader.header(&item.id)? {
                    *cached = Some((item.id, size));
                    Some(size)
                } else {
                    None
                };
                stream_size = size.filter(|&size| size > threshold);
            }
            if stream_size.is_none() {
                // As below, a blob whose name is not archived is read too.
                blobs.push(item.id);
                recipes.push((out.len(), recipe, substitute && item.mode != 0o120000));
            }
        }
        let Some(path) = relative else { continue };
        if path.is_empty() && !opts.prefix.ends_with(b"/") {
            continue;
        }
        let mut name = opts.prefix.to_vec();
        name.extend_from_slice(path);
        // A prefix need not end in a slash. Its last component and the
        // first tree component can form a reserved name together.
        if !opts.prefix.is_empty() && !opts.prefix.ends_with(b"/") {
            RepoPath::new(&name)?;
        }
        if dir && !path.is_empty() {
            name.push(b'/');
        }
        out.push(Entry { id: item.id, mode: item.mode, binary, stream_size, name, data });
    }
    // Results, conversion and errors keep the order of the tree.
    drop(reader);
    let bodies = objects.read_all(&blobs)?;
    for ((id, (position, recipe, substitute)), (kind, mut data)) in blobs.into_iter().zip(recipes).zip(bodies) {
        match kind {
            Ok(ObjectKind::Blob) => (),
            Ok(_) => return Err(Error::corrupt("expected archive blob")),
            Err(err)
                if matches!(err.reason(), fori_core::Reason::Missing(_))
                    && crate::submodule::children::partial(&ctx.repo) =>
            {
                wants.push(id);
                continue;
            }
            Err(err) => return Err(err),
        }
        if let Some((recipe, eol)) = recipe {
            let crlf = eol.convert(&data);
            recipe.apply(id, &mut data, &mut scratch, crlf)?;
        }
        if substitute && let Some(entry) = origin {
            data = expand(ctx, &data, entry, &mut described)?;
        }
        if let Some(entry) = out.get_mut(position).filter(|entry| entry.id == id) {
            entry.data = data;
        }
    }
    if let Some((_, path)) = found.iter().zip(&opts.paths).find(|(hit, _)| !**hit) {
        return Err(Error::invalid(format!("pathspec '{}' did not match any files", path.to_string_lossy())));
    }
    Ok(out)
}
fn expand<H: HashKind>(
    ctx: &Context<'_>,
    mut data: &[u8],
    entry: &pretty::Entry<'_, H>,
    described: &mut bool,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(8).position(|p| p == b"$Format:") {
        let (plain, tail) = data.split_at(pos);
        let Some(rest) = tail.strip_prefix(b"$Format:") else {
            break;
        };
        let Some(end) = rest.iter().position(|&b| b == b'$') else {
            break;
        };
        let (pattern, next) = rest.split_at(end);
        if pattern.windows(2).any(|s| matches!(s, b"%d" | b"%D" | b"%N")) {
            return Err(Error::unsupported("archive decorations"));
        }
        out.extend_from_slice(plain);
        let mut fmt = pretty::Format { style: [b"format:", pattern].concat(), ..Default::default() };
        if pattern.windows(11).any(|s| s == b"%(describe)") {
            let mut value = Vec::new();
            if !*described && let Some(mut desc) = crate::describe::Description::prepare(ctx, entry.store, pattern)? {
                desc.render(entry.store, entry.id, &mut value)?;
                *described = true;
            }
            fmt.description = Some(value);
        }
        entry.render(&fmt, &mut out)?;
        data = next.strip_prefix(b"$").unwrap_or_default();
    }
    out.extend_from_slice(data);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_times() -> Result<()> {
        assert_eq!(mtime(b"2002-02-02T02:02:02-0200")?, (1_012_622_522, false));
        assert_eq!(mtime(b"@1700000000")?, (1_700_000_000, false));
        assert_eq!(mtime(b"@4294967296 +0000")?, (4_294_967_296, false));
        let (date, date_only) = mtime(b"2001-01-01")?;
        assert!(date_only && (978_307_200..978_393_600).contains(&date));
        Ok(())
    }

    #[test]
    fn zip_diff_overrides_content_detection() -> Result<()> {
        for (binary, data) in [(true, b'x'), (false, 0)] {
            let entry = Entry::<Sha1> {
                id: Id::null(),
                mode: 0o100644,
                binary: Some(binary),
                stream_size: None,
                name: vec![b'f'],
                data: vec![data],
            };
            let bytes = zip::encode(&[entry], None, 1_000_000_000, 0)?;
            let offset = bytes.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
            assert_eq!(bytes[offset + 36], u8::from(!binary));
        }
        Ok(())
    }
    #[test]
    fn streaming_tar_boundaries() -> Result<()> {
        for len in [1, 511, 512, 513, 8192, 9216, 9728, 10240] {
            let mut entries = (*b"abc").map(|name| Entry::<Sha1> {
                id: Id::null(),
                mode: 0o100644,
                binary: None,
                stream_size: None,
                name: vec![name],
                data: vec![name; len],
            });
            let expected = tar::encode(&entries, None, 0, 2)?;
            let bodies = [0, 2].map(|i| {
                entries[i].stream_size = Some(len as u64);
                std::mem::take(&mut entries[i].data)
            });
            let mut bodies = bodies.into_iter();
            let mut actual = Vec::new();
            let tail = tar::encode_with(&entries, None, 0, 2, 1024, |prefix, body| {
                actual.extend_from_slice(prefix);
                if let Some((_, size)) = body {
                    assert_eq!(size, len as u64);
                    actual.extend(bodies.next().unwrap());
                }
                Ok(())
            })?;
            actual.extend(tail);
            assert_eq!(actual, expected);
        }
        Ok(())
    }

    #[test]
    fn streaming_tar_large_header() {
        let entry = Entry::<Sha1> {
            id: Id::null(),
            mode: 0o100644,
            binary: None,
            stream_size: Some((1 << 36) + 1),
            name: b"file".to_vec(),
            data: Vec::new(),
        };
        let mut called = false;
        let result = tar::encode_with(&[entry], None, 0, 2, usize::MAX, |prefix, body| {
            assert_eq!(body.unwrap().1, (1 << 36) + 1);
            called = true;
            assert_eq!(prefix.len(), 1536);
            assert!(prefix[512..].starts_with(b"20 size=68719476737\n"));
            assert_eq!(&prefix[1024 + 124..1024 + 136], b"00000000000\0");
            Err(output_error(std::io::ErrorKind::BrokenPipe.into()))
        });
        assert!(called);
        assert!(
            matches!(result.unwrap_err().reason(), fori_core::Reason::Io { source, .. } if source.kind() == std::io::ErrorKind::BrokenPipe)
        );
    }

    #[test]
    fn damaged_entry_fields() {
        let mut seed = 11u32;
        for i in 0..4096 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let mut name = vec![b'n'; i % 325];
            if let Some(b) = name.get_mut(seed as usize % 325) {
                *b = (seed >> 24) as u8;
            }
            let mode = match i % 5 {
                0 => 0o120000,
                1 => 0o100644,
                2 => 0o100755,
                3 => 0o040000,
                _ => seed,
            };
            let entries = [Entry::<Sha1> {
                id: Id::null(),
                mode,
                binary: None,
                stream_size: None,
                name,
                data: vec![b'x'; i % 127],
            }];
            let stamp = if i % 2 == 0 { u64::from(seed) } else { u64::MAX - u64::from(seed) };
            let _ = tar::encode(&entries, Some(Id::null()), stamp, 2);
            let _ = zip::encode(&entries, Some(Id::null()), stamp, 0);
        }
    }
}
