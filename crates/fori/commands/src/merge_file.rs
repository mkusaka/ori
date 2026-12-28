use crate::{Context, ExitStatus, output_error, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256, hash_object};
use fori_diff::text::{
    Algorithm,
    merge::{Favor, Merger, Settings, Style},
};
use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, args),
        Format::Sha256 => execute::<Sha256>(ctx, args),
    }
}

struct Options<'a> {
    settings: Settings<'a>,
    stdout: bool,
    objects: bool,
    quiet: bool,
    names: [&'a OsString; 3],
}

fn parse<'a>(args: &'a [OsString], style: Option<&[u8]>) -> Result<Options<'a>> {
    let mut settings = Settings {
        style: match style {
            None | Some(b"merge") => Style::Merge,
            Some(b"diff3") => Style::Diff3,
            Some(b"zdiff3") => Style::ZDiff3,
            _ => return Err(Error::invalid("unknown conflict style")),
        },
        ..Settings::default()
    };
    let (mut stdout, mut objects, mut quiet) = (false, false, false);
    let mut names = Vec::new();
    let mut labels = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let value = |iter: &mut std::slice::Iter<'a, OsString>| {
            iter.next().map(|s| s.as_bytes()).ok_or_else(|| Error::invalid("missing merge-file argument"))
        };
        match arg.as_bytes() {
            b"--" => {
                names.extend(args);
                break;
            }
            b"--stdout" | b"-p" => stdout = true,
            b"--object-id" => objects = true,
            b"-q" | b"--quiet" => quiet = true,
            b"--ours" => settings.favor = Favor::Ours,
            b"--theirs" => settings.favor = Favor::Theirs,
            b"--union" => settings.favor = Favor::Union,
            b"--diff3" => settings.style = Style::Diff3,
            b"--zdiff3" => settings.style = Style::ZDiff3,
            b"-L" => labels.push(value(&mut args)?),
            [b'-', b'L', label @ ..] => labels.push(label),
            raw @ (b"--marker-size" | b"--diff-algorithm") => set_option(&mut settings, raw, value(&mut args)?)?,
            raw if raw.starts_with(b"-") && raw != b"-" => {
                let mut parts = raw.splitn(2, |b| *b == b'=');
                match (parts.next(), parts.next()) {
                    (Some(key), Some(v)) => set_option(&mut settings, key, v)?,
                    _ => return Err(Error::unsupported("merge-file option")),
                }
            }
            _ => names.push(arg),
        }
    }
    let names: [_; 3] = names.try_into().map_err(|_| Error::invalid("merge-file needs three inputs"))?;
    if labels.len() > 3 {
        return Err(Error::invalid("too many labels"));
    }
    let mut labels = labels.into_iter();
    [settings.ours, settings.base, settings.theirs] = names.map(|name| labels.next().unwrap_or(name.as_bytes()));
    Ok(Options { settings, stdout, objects, quiet, names })
}

fn set_option(settings: &mut Settings<'_>, key: &[u8], value: &[u8]) -> Result<()> {
    match key {
        b"--marker-size" => {
            let size = revision::number(value)?;
            settings.marker_size =
                if size == 0 { 7 } else { u16::try_from(size).map_err(|_| Error::unsupported("large marker size"))? };
        }
        b"--diff-algorithm" => {
            settings.diff.minimal = value == b"minimal";
            settings.diff.algorithm = match value {
                b"myers" | b"minimal" | b"default" => Algorithm::Myers,
                b"patience" => Algorithm::Patience(&[]),
                b"histogram" => Algorithm::Histogram,
                _ => return Err(Error::invalid("unknown diff algorithm")),
            };
        }
        _ => return Err(Error::unsupported("merge-file option")),
    }
    Ok(())
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let opts = parse(args, ctx.repo.config.get("merge.conflictstyle"))?;
    let store = opts.objects.then(|| ctx.objects::<H>()).transpose()?;
    let mut inputs = [Vec::new(), Vec::new(), Vec::new()];
    for (name, buf) in opts.names.into_iter().zip(&mut inputs) {
        if let Some(store) = &store {
            let empty = hash_object::<H>(ObjectKind::Blob, b"")?;
            if Id::<H>::from_hex(name.as_bytes()) == Some(empty) {
                continue;
            }
            let id = revision::resolve::<H>(ctx, name.as_bytes())?.id;
            if store.read(&id, buf)? != ObjectKind::Blob {
                return Err(Error::invalid("not a blob"));
            }
        } else {
            let path = ctx.cwd.join(name);
            *buf = std::fs::read(&path).map_err(|e| Error::io("read", path, e))?;
        }
        if fori_diff::text::is_binary(buf) {
            if !opts.quiet {
                eprintln!("error: Cannot merge binary files: {}", name.to_string_lossy());
            }
            return Ok(ExitStatus::Fatal);
        }
    }
    let [ours, base, theirs] = inputs;
    let outcome = Merger::default().merge_file(&base, &ours, &theirs, opts.settings)?;
    let status = match outcome.conflicts {
        0 => ExitStatus::Success,
        1 => ExitStatus::Failure,
        2 => ExitStatus::NoMatch,
        _ => return Err(Error::unsupported("merge-file exit code above two")),
    };
    if opts.stdout {
        ctx.out.write_all(&outcome.data).map_err(output_error)?;
    } else if let Some(store) = store {
        let id = if outcome.data.is_empty() {
            hash_object::<H>(ObjectKind::Blob, b"")?
        } else {
            store.write(ObjectKind::Blob, &outcome.data)?
        };
        ctx.line(id.hex().as_bytes())?;
    } else {
        let [dest, ..] = opts.names;
        let path = ctx.cwd.join(dest);
        std::fs::write(&path, outcome.data).map_err(|e| Error::io("write", path, e))?;
    }
    Ok(status)
}
