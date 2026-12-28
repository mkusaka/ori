use crate::{Context, ExitStatus, config::editor, effects::refs, for_each_ref, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, Target};
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    os::unix::ffi::{OsStrExt, OsStringExt},
};

#[derive(Default)]
struct Options<'a> {
    names: Vec<&'a [u8]>,
    messages: Vec<&'a [u8]>,
    file: Option<&'a [u8]>,
    cleanup: Option<&'a [u8]>,
    annotate: bool,
    edit: bool,
    force: bool,
    log: bool,
    delete: bool,
    list: bool,
    filters: Vec<OsString>,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opt = Options::default();
    let mut args = args.iter().map(|s| s.as_bytes()).peekable();
    while let Some(arg) = args.next() {
        if arg == b"--" {
            opt.names.extend(args);
            break;
        }
        if !arg.starts_with(b"-") {
            opt.names.push(arg);
            continue;
        }
        let mut pair = arg.splitn(2, |&c| c == b'=');
        let key = pair.next().unwrap_or_default();
        let value = pair.next();
        let mut required = || value.or_else(|| args.next()).ok_or_else(|| Error::invalid("missing tag argument"));
        match key {
            b"-m" | b"--message" => opt.messages.push(required()?),
            b"-F" | b"--file" => opt.file = Some(required()?),
            b"--cleanup" => opt.cleanup = Some(required()?),
            b"--format" | b"--sort" | b"--points-at" => {
                opt.filters.push(OsStr::from_bytes(key).to_owned());
                opt.filters.push(OsStr::from_bytes(required()?).to_owned());
            }
            b"--contains" | b"--no-contains" | b"--merged" | b"--no-merged" => {
                let target = value.or_else(|| args.next_if(|v| !v.starts_with(b"-"))).unwrap_or(b"HEAD");
                opt.filters.push(OsString::from_vec([key, b"=", target].concat()));
            }
            _ if value.is_some() => return Ok(ExitStatus::Usage),
            b"-a" | b"--annotate" => opt.annotate = true,
            b"-e" | b"--edit" => opt.edit = true,
            b"-d" | b"--delete" => opt.delete = true,
            b"-l" | b"--list" => opt.list = true,
            b"-f" | b"--force" => opt.force = true,
            b"--create-reflog" => opt.log = true,
            _ => return Err(Error::unsupported("tag option")),
        }
    }
    opt.annotate |= opt.edit || opt.file.is_some() || !opt.messages.is_empty();
    if !matches!(opt.cleanup, None | Some(b"strip" | b"verbatim" | b"whitespace")) {
        return Err(Error::invalid("invalid cleanup mode"));
    }
    if opt.file.is_some() && !opt.messages.is_empty() {
        return Err(Error::invalid("only one -F or -m option is allowed"));
    }
    if opt.list || opt.names.is_empty() {
        if opt.delete || opt.force || opt.annotate || opt.log || opt.cleanup.is_some() {
            return Ok(ExitStatus::Usage);
        }
        return list(ctx, opt);
    }
    if !opt.filters.is_empty() || (opt.delete && (opt.force || opt.annotate || opt.log || opt.cleanup.is_some())) {
        return Ok(ExitStatus::Usage);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => change::<Sha1>(ctx, &opt),
        Format::Sha256 => change::<Sha256>(ctx, &opt),
    }
}

fn list(ctx: &mut Context<'_>, opt: Options<'_>) -> Result<ExitStatus> {
    let mut args = vec![OsString::from("--format=%(refname:strip=2)")];
    for sort in ctx.repo.config.all("tag.sort").flatten() {
        args.push(OsString::from_vec([b"--sort=".as_slice(), sort].concat()));
    }
    args.extend(opt.filters);
    args.push("--".into());
    if opt.names.is_empty() {
        args.push("refs/tags/".into());
    }
    for pattern in opt.names {
        args.push(OsString::from_vec([b"refs/tags/".as_slice(), pattern].concat()));
    }
    for_each_ref::run(ctx, &args)
}

fn change<H: HashKind>(ctx: &mut Context<'_>, opt: &Options<'_>) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    let objects = ctx.objects::<H>()?;
    let mut status = ExitStatus::Success;
    let mut deletes = Vec::new();
    let mut output = Vec::new();
    if !opt.delete && opt.names.len() > 2 {
        return Ok(ExitStatus::Usage);
    }
    for &tag in &opt.names {
        let full = [b"refs/tags/".as_slice(), tag].concat();
        let name = RefName::new(&full)?;
        let old = match store.read(name)? {
            Some(Target::Direct(id, _)) => Some(id),
            Some(Target::Symbolic(_)) => return Err(Error::unsupported("symbolic tag")),
            None => None,
        };
        let (new, action) = if opt.delete {
            if old.is_none() {
                eprintln!("error: tag '{}' not found.", String::from_utf8_lossy(tag));
                status = ExitStatus::Failure;
                continue;
            }
            deletes.push(refs::UnconditionalDelete(full));
            (None, b"Deleted tag '".as_slice())
        } else {
            if tag.starts_with(b"-") {
                return Err(Error::invalid("invalid tag name"));
            }
            if old.is_some() && !opt.force {
                return Err(Error::invalid(format!("tag '{}' already exists", String::from_utf8_lossy(tag))));
            }
            let target = opt.names.get(1).copied().unwrap_or(b"HEAD");
            let id = revision::resolve::<H>(ctx, target)?.id;
            let kind = objects.header(&id)?.0;
            let log = log_message(ctx, &objects, id, kind)?;
            let new = if opt.annotate || ctx.repo.config.boolean("tag.gpgsign", false)? {
                annotated(ctx, opt, &objects, tag, id, kind, old)?
            } else {
                id
            };
            let edit = Edit {
                name,
                expected: old.map_or(Expected::Missing, Expected::Id),
                change: Change::Set(new),
                follow: Follow::NoDeref,
                message: &log,
            };
            refs::publish(ctx, &*store, &[edit], opt.log)?;
            if opt.edit || (opt.annotate && opt.messages.is_empty() && opt.file.is_none()) {
                let _ = fs::remove_file(ctx.repo.layout.git_dir.join("TAG_EDITMSG"));
            }
            (Some(new), b"Updated tag '".as_slice())
        };
        if let Some(id) = old
            && new != Some(id)
        {
            let hex = id.hex();
            let short = revision::abbreviated(&objects, id, &hex, revision::minimum(&ctx.repo.config, &objects)?)?;
            output.push([action, tag, b"' (was ", short, b")"].concat());
        }
        if !opt.delete {
            break;
        }
    }
    refs::delete_names(ctx, &*store, &deletes)?;
    for message in output {
        ctx.line(&message)?;
    }
    Ok(status)
}

fn annotated<H: HashKind>(
    ctx: &Context<'_>,
    opt: &Options<'_>,
    objects: &ObjectStore<H>,
    tag: &[u8],
    id: Id<H>,
    kind: ObjectKind,
    old: Option<Id<H>>,
) -> Result<Id<H>> {
    let config = &ctx.repo.config;
    if config.boolean("tag.gpgsign", false)? || config.boolean("tag.forcesignannotated", false)? {
        return Err(Error::unsupported("tag signing"));
    }
    let mut raw = match opt.file {
        Some(b"-") => {
            let mut buf = Vec::new();
            std::io::stdin().read_to_end(&mut buf).map_err(|e| Error::io("read", "stdin", e))?;
            buf
        }
        Some(file) => {
            let path = ctx.cwd.join(OsStr::from_bytes(file));
            fs::read(&path).map_err(|e| Error::io("read", path, e))?
        }
        None => opt.messages.join(b"\n\n".as_slice()),
    };
    let given = opt.file.is_some() || !opt.messages.is_empty();
    let comment = editor::comment(ctx)?;
    if opt.edit || !given {
        if !raw.is_empty() {
            if !raw.ends_with(b"\n") {
                raw.push(b'\n');
            }
        } else if let Some(old) = old {
            let mut buf = Vec::new();
            if objects.read(&old, &mut buf)? == ObjectKind::Tag {
                let previous = fori_history::Tag::<H>::parse(&buf)?;
                if previous.signatures().next().is_some() {
                    return Err(Error::unsupported("editing signed tag"));
                }
                raw.extend_from_slice(previous.message());
            }
        } else {
            // Git builtin/tag.c:tag_template and tag_template_nocleanup.
            let suffix = if matches!(opt.cleanup, None | Some(b"strip")) {
                b"' will be ignored.\n".as_slice()
            } else {
                b"' will be kept; you may remove them yourself if you want to.\n"
            };
            raw = [
                b"\n".as_slice(),
                comment,
                b"\n",
                comment,
                b" Write a message for tag:\n",
                comment,
                b"   ",
                tag,
                b"\n",
                comment,
                b" Lines starting with '",
                comment,
                suffix,
            ]
            .concat();
        }
        raw = editor::edit(ctx, "TAG_EDITMSG", &raw)?;
    }
    let mut body = format!("object {id}\ntype {}\ntag ", kind.name()).into_bytes();
    body.extend_from_slice(tag);
    body.extend_from_slice(b"\ntagger ");
    body.extend_from_slice(&config.committer()?);
    body.extend_from_slice(b"\n\n");
    let start = body.len();
    match opt.cleanup.unwrap_or(b"strip") {
        b"verbatim" => body.extend_from_slice(&raw),
        b"strip" => editor::strip(&raw, Some(comment), &mut body),
        b"whitespace" => editor::strip(&raw, None, &mut body),
        _ => return Err(Error::invalid("invalid cleanup mode")),
    }
    if !given && body.len() == start {
        return Err(Error::invalid("no tag message?"));
    }
    objects.write(ObjectKind::Tag, &body)
}

fn log_message<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    id: Id<H>,
    kind: ObjectKind,
) -> Result<Vec<u8>> {
    let mut line = if let Some(action) = std::env::var_os("GIT_REFLOG_ACTION") {
        action.into_vec()
    } else {
        let hex = id.hex();
        let short = revision::abbreviated(objects, id, &hex, revision::minimum(&ctx.repo.config, objects)?)?;
        [b"tag: tagging ".as_slice(), short].concat()
    };
    line.extend_from_slice(b" (");
    match kind {
        ObjectKind::Commit => {
            let mut buf = Vec::new();
            objects.read(&id, &mut buf)?;
            let commit = fori_history::Commit::<H>::parse(&buf)?;
            let subject = commit.message().split(|&b| b == b'\n').find(|s| !s.is_empty()).unwrap_or_default();
            line.extend_from_slice(subject);
            let time = i64::try_from(commit.time)
                .ok()
                .and_then(|t| jiff::Timestamp::from_second(t).ok())
                .ok_or_else(|| Error::invalid("invalid commit time"))?;
            line.extend_from_slice(format!(", {}", time.strftime("%Y-%m-%d")).as_bytes());
        }
        ObjectKind::Tag => line.extend_from_slice(b"other tag object"),
        ObjectKind::Tree => line.extend_from_slice(b"tree object"),
        ObjectKind::Blob => line.extend_from_slice(b"blob object"),
    }
    line.push(b')');
    Ok(line)
}
