use crate::{Context, ExitStatus, output_error};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_odb::ReceiveOptions;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let storage = ctx.storage()?;
    let mut opts = ReceiveOptions {
        fsync_pack: storage.fsync_pack,
        fsync_index: storage.fsync_pack_metadata,
        compression: Some(storage.loose_compression),
        workers: storage.pack_threads,
        no_reverse_index: !storage.write_reverse_index,
        index_v1: match ctx.repo.config.integer("pack.indexversion", 2)? {
            0 | 1 => true,
            2 => false,
            _ => return Err(Error::invalid("invalid pack.indexVersion")),
        },
        ..Default::default()
    };
    let mut stdin = false;
    let mut format = None;
    let mut fsck = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let bytes = arg.as_bytes();
        match bytes {
            b"--stdin" => stdin = true,
            b"--fix-thin" => opts.fix_thin = true,
            b"--strict" => opts.strict = true,
            b"--fsck-objects" => opts.fsck_objects = true,
            _ if bytes.starts_with(b"--strict=") || bytes.starts_with(b"--fsck-objects=") => {
                opts.strict |= bytes.starts_with(b"--strict=");
                opts.fsck_objects = true;
                let settings = bytes.splitn(2, |&b| b == b'=').nth(1).unwrap_or_default();
                for setting in settings.split(|&b| matches!(b, b',' | b' ' | b'|')).filter(|s| !s.is_empty()) {
                    let mut pair = setting.splitn(2, |&b| matches!(b, b'=' | b':'));
                    let key = pair.next().unwrap_or_default();
                    let value = pair.next().ok_or_else(|| Error::invalid("invalid fsck option"))?;
                    fsck.push((key, value));
                }
            }
            b"--keep" => {
                opts.keep = Some(Vec::new());
                opts.explicit_keep = true;
            }
            b"--rev-index" => opts.no_reverse_index = false,
            b"--index-version=1" => opts.index_v1 = true,
            b"--index-version=2" => opts.index_v1 = false,
            b"--no-rev-index" => opts.no_reverse_index = true,
            b"-o" => opts.output = Some(ctx.cwd.join(args.next().ok_or_else(|| Error::invalid("missing index path"))?)),
            _ if let Some(message) = bytes.strip_prefix(b"--keep=") => {
                opts.keep = Some(message.to_vec());
                opts.explicit_keep = true;
            }
            _ if bytes.starts_with(b"--object-format=") => {
                format = Some(Format::from_name(&bytes[16..]).ok_or_else(|| Error::invalid("unknown object format"))?)
            }
            _ if bytes.starts_with(b"--threads=") => {
                let n = crate::revision::number(&bytes[10..])?;
                opts.workers = (n != 0).then_some(n);
            }
            _ if bytes.starts_with(b"-") => return Err(Error::unsupported("index-pack option")),
            _ if opts.pack_path.is_none() => opts.pack_path = Some(ctx.cwd.join(OsStr::from_bytes(bytes))),
            _ => return Ok(ExitStatus::Usage),
        }
    }
    if !stdin && opts.fix_thin {
        return Err(Error::invalid("--fix-thin requires --stdin"));
    }
    if !opts.no_reverse_index && opts.output.as_ref().is_some_and(|path| path.extension().is_none_or(|e| e != "idx")) {
        return Err(Error::invalid("index file name must end with .idx"));
    }
    if !stdin && opts.pack_path.is_none() {
        return Ok(ExitStatus::Usage);
    }
    if stdin && format.is_some() {
        return Err(Error::invalid("--object-format cannot be used with --stdin"));
    }
    if opts.output.is_none() && opts.pack_path.as_ref().is_some_and(|p| p.extension().is_none_or(|e| e != "pack")) {
        return Err(Error::invalid("packfile name must end with .pack"));
    }
    let format = format.unwrap_or(ctx.repo.layout.format);
    opts.fsck.modules = Some(modules);
    for (key, value) in fsck {
        match format {
            Format::Sha1 => opts.fsck.setting::<Sha1>(key, value, &ctx.cwd)?,
            Format::Sha256 => opts.fsck.setting::<Sha256>(key, value, &ctx.cwd)?,
        }
    }
    match format {
        Format::Sha1 => receive::<Sha1>(ctx, opts, stdin),
        Format::Sha256 => receive::<Sha256>(ctx, opts, stdin),
    }
}
pub(crate) fn modules(bytes: &[u8], policy: &fori_odb::Fsck) -> Result<()> {
    let mut config = fori_repo::Config::default();
    if config.parse(fori_repo::Source { scope: fori_repo::Scope::Local, file: None }, bytes).is_err() {
        return policy.issue("gitmodulesparse");
    }
    for (_, key, value) in config.entries() {
        let Some(key) = key.strip_prefix(b"submodule.") else { continue };
        let Some(at) = key.iter().rposition(|&b| b == b'.') else { continue };
        let (name, attr) = key.split_at(at);
        if name.is_empty() || name.split(|&b| matches!(b, b'/' | b'\\')).any(|part| part == b"..") {
            policy.issue("gitmodulesname")?;
        }
        let Some(value) = value else { continue };
        match attr {
            b".path" if value.starts_with(b"-") => policy.issue("gitmodulespath")?,
            b".update" if value.starts_with(b"!") => policy.issue("gitmodulesupdate")?,
            b".url" if invalid_url(value) => policy.issue("gitmodulesurl")?,
            _ => (),
        }
    }
    Ok(())
}
fn invalid_url(mut url: &[u8]) -> bool {
    if url.starts_with(b"-") {
        return true;
    }
    let curl = [b"http:".as_slice(), b"https:", b"ftp:", b"ftps:"].into_iter().find_map(|scheme| {
        let tail = url.strip_prefix(scheme)?;
        tail.strip_prefix(b":").or_else(|| tail.starts_with(b"//").then_some(url))
    });
    let newline = || url.contains(&b'\n') || url.windows(3).any(|w| w.eq_ignore_ascii_case(b"%0a"));
    if let Some(curl) = curl {
        return newline() || !valid_curl_url(curl);
    }
    if (url.starts_with(b"./") || url.starts_with(b"../") || url.starts_with(b"git://")) && newline() {
        return true;
    }
    let mut parent = false;
    while let Some(tail) = url.strip_prefix(b"../").or_else(|| url.strip_prefix(b"./")) {
        parent |= url.starts_with(b"../");
        url = tail;
    }
    parent && matches!(url.first(), Some(b':' | b'/'))
}
// Structural checks in Git urlmatch.c:url_normalize, used only by curl transports.
fn valid_curl_url(url: &[u8]) -> bool {
    let Some(n) = url.iter().position(|&c| c == b':') else { return false };
    let (scheme, tail) = url.split_at(n);
    let Some(rest) = tail.strip_prefix(b"://") else { return false };
    if !scheme.first().is_some_and(u8::is_ascii_alphabetic)
        || !scheme.iter().all(|c| c.is_ascii_alphanumeric() || b"+.-".contains(c))
    {
        return false;
    }
    if rest.split(|&c| c == b'%').skip(1).any(|s| !s.get(..2).is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)))
    {
        return false;
    }
    let end = rest.iter().position(|c| b"/?#".contains(c)).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let host = authority.splitn(2, |&c| c == b'@').last().unwrap_or_default();
    let empty = host.is_empty() || host.starts_with(b":");
    if empty && !scheme.eq_ignore_ascii_case(b"file") {
        return false;
    }
    if !host.iter().all(|c| c.is_ascii_alphanumeric() || b".-_[:]".contains(c)) {
        return false;
    }
    if let Some(n) = host.iter().rposition(|&c| matches!(c, b':' | b']'))
        && let Some(port) = host.split_at(n).1.strip_prefix(b":")
        && !port.is_empty()
        && (empty
            || !port.iter().all(u8::is_ascii_digit)
            || std::str::from_utf8(port).ok().and_then(|s| s.parse::<u16>().ok()).unwrap_or_default() == 0)
    {
        return false;
    }
    let path = path.split(|c| matches!(c, b'?' | b'#')).next().unwrap_or_default();
    let mut depth = 0usize;
    for mut component in path.strip_prefix(b"/").unwrap_or(path).split(|&c| c == b'/') {
        let mut dots = 0;
        while !component.is_empty() && dots < 3 {
            if let Some(tail) = component
                .strip_prefix(b".")
                .or_else(|| component.strip_prefix(b"%2e"))
                .or_else(|| component.strip_prefix(b"%2E"))
            {
                component = tail;
                dots += 1;
            } else {
                break;
            }
        }
        match (component.is_empty(), dots) {
            (true, 1) => (),
            (true, 2) => {
                let Some(parent) = depth.checked_sub(1) else { return false };
                depth = parent;
            }
            _ => depth += 1,
        }
    }
    true
}
fn receive<H: HashKind>(ctx: &mut Context<'_>, mut opts: ReceiveOptions, stdin: bool) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let received = if stdin {
        opts.pipe = std::fs::metadata("/dev/stdin").is_ok_and(|m| m.file_type().is_fifo() || m.file_type().is_socket());
        store.receive(io::stdin().lock(), &opts)?
    } else {
        store.receive_file(&opts)?
    };
    let verified = if opts.strict {
        received.verify(&mut fori_history::History::new(&store, Default::default()))?
    } else {
        received.verify(&mut &store)?
    };
    let result = verified.install()?;
    if let Some(guard) = result.guard {
        guard.persist();
    }
    if stdin {
        ctx.out.write_all(if result.kept { b"keep\t" } else { b"pack\t" }).map_err(output_error)?;
    }
    ctx.line(result.checksum.hex().as_str().as_bytes())?;
    ctx.out.write_all(&result.tail).map_err(output_error)?;
    Ok(ExitStatus::Success)
}
