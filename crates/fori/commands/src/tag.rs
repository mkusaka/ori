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
    trailers: Vec<Vec<u8>>,
    ignore_case: bool,
    file: Option<&'a [u8]>,
    cleanup: Option<&'a [u8]>,
    annotate: bool,
    edit: bool,
    sign: Option<bool>,
    signing_key: Option<&'a [u8]>,
    verify: bool,
    force: bool,
    log: bool,
    delete: bool,
    list: bool,
    lines: usize,
    column: Option<&'a [u8]>,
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
        // A value-taking short option consumes the entire suffix, including
        // '=' and spaces. Do this before splitting long options at '='.
        if let Some(mut flags) = arg.strip_prefix(b"-").filter(|s| !s.starts_with(b"-")) {
            while let [flag @ (b'a' | b'f'), tail @ ..] = flags {
                if *flag == b'a' {
                    opt.annotate = true;
                } else {
                    opt.force = true;
                }
                flags = tail;
            }
            match flags {
                [] if arg != b"-" => continue,
                [flag @ (b'm' | b'F'), tail @ ..] => {
                    let value = if tail.is_empty() {
                        args.next().ok_or_else(|| Error::invalid("missing tag argument"))?
                    } else {
                        tail
                    };
                    if *flag == b'm' {
                        opt.messages.push(value);
                    } else {
                        opt.file = Some(value);
                    }
                    continue;
                }
                _ => (),
            }
        }
        let mut pair = arg.splitn(2, |&c| c == b'=');
        let key = pair.next().unwrap_or_default();
        let value = pair.next();
        let mut required = || value.or_else(|| args.next()).ok_or_else(|| Error::invalid("missing tag argument"));
        match key {
            b"-h" if value.is_none() => return crate::help::usage(ctx.out, b"tag"),
            b"--message" => opt.messages.push(required()?),
            b"--trailer" => opt.trailers.push(required()?.to_vec()),
            b"--file" => opt.file = Some(required()?),
            b"--cleanup" => opt.cleanup = Some(required()?),
            [b'-', b'u', _, ..] => {
                opt.signing_key = arg.strip_prefix(b"-u");
                opt.sign = Some(true);
            }
            b"-u" | b"--local-user" => {
                opt.signing_key = Some(required()?);
                opt.sign = Some(true);
            }
            b"--column" => opt.column = Some(value.unwrap_or(b"always")),
            b"--no-column" => opt.column = Some(b"never"),
            b"--color" | b"--no-color" => opt.filters.push(OsStr::from_bytes(arg).to_owned()),
            b"--format" | b"--sort" => {
                opt.filters.push(OsStr::from_bytes(key).to_owned());
                opt.filters.push(OsStr::from_bytes(required()?).to_owned());
            }
            b"--no-with" | b"--no-without" => return Ok(ExitStatus::Usage),
            b"--points-at" | b"--contains" | b"--no-contains" | b"--with" | b"--without" | b"--merged"
            | b"--no-merged" => {
                opt.list = true;
                let key = match key {
                    b"--with" => b"--contains".as_slice(),
                    b"--without" => b"--no-contains",
                    _ => key,
                };
                let target = value.or_else(|| args.next()).unwrap_or(b"HEAD");
                if target.starts_with(b"-") {
                    eprintln!("error: malformed object name {}", String::from_utf8_lossy(target));
                    return Ok(ExitStatus::Usage);
                }
                opt.filters.push(OsString::from_vec([key, b"=", target].concat()));
            }
            _ if value.is_some() => return Ok(ExitStatus::Usage),
            b"--no-trailer" => opt.trailers.clear(),
            b"--no-sort" | b"--omit-empty" | b"--no-omit-empty" => opt.filters.push(OsStr::from_bytes(key).to_owned()),
            b"-i" | b"--ignore-case" | b"--no-ignore-case" => opt.ignore_case = key != b"--no-ignore-case",
            b"--annotate" => opt.annotate = true,
            b"-s" | b"--sign" => opt.sign = Some(true),
            b"--no-sign" => opt.sign = Some(false),
            b"-v" | b"--verify" => opt.verify = true,
            b"-e" | b"--edit" => opt.edit = true,
            b"-d" | b"--delete" => opt.delete = true,
            b"-l" | b"--list" => opt.list = true,
            [b'-', b'n', count @ ..] => {
                opt.list = true;
                opt.lines = if count.is_empty() { 1 } else { revision::number(count)? };
            }
            b"--force" => opt.force = true,
            b"--create-reflog" => opt.log = true,
            _ => return Err(Error::unsupported("tag option")),
        }
    }
    if opt.ignore_case {
        opt.filters.push(OsString::from("--ignore-case"));
    }
    if !opt.trailers.is_empty() {
        crate::mail::check_commit_trailers(&ctx.repo.config)?;
        opt.annotate = true;
    }
    let explicit_annotate = opt.annotate;
    opt.annotate |= opt.edit || opt.file.is_some() || !opt.messages.is_empty() || opt.sign == Some(true);
    if opt.verify {
        if opt.names.is_empty() || opt.delete || opt.list || opt.annotate || opt.force {
            return Ok(ExitStatus::Usage);
        }
        let mut spec = None;
        for pair in opt.filters.chunks(2) {
            match pair {
                [key, value] if key == "--format" => spec = Some(value.as_bytes()),
                _ => return Ok(ExitStatus::Usage),
            }
        }
        let mut format = spec.map(crate::verify_signature::VerifiedFormat::parse).transpose()?;
        return match ctx.repo.layout.format {
            Format::Sha1 => verify::<Sha1>(ctx, &opt.names, format.as_mut()),
            Format::Sha256 => verify::<Sha256>(ctx, &opt.names, format.as_mut()),
        };
    }
    if !matches!(opt.cleanup, None | Some(b"strip" | b"verbatim" | b"whitespace")) {
        return Err(Error::invalid("invalid cleanup mode"));
    }
    if opt.file.is_some() && !opt.messages.is_empty() {
        return Err(Error::invalid("only one -F or -m option is allowed"));
    }
    if opt.list || opt.names.is_empty() && !opt.delete {
        if opt.delete || opt.force || opt.annotate || opt.log || opt.cleanup.is_some() {
            return Ok(ExitStatus::Usage);
        }
        return list(ctx, opt);
    }
    if !opt.filters.is_empty() || (opt.delete && (opt.force || opt.annotate || opt.log || opt.cleanup.is_some())) {
        return Ok(ExitStatus::Usage);
    }
    if opt.delete && opt.names.is_empty() {
        return Ok(ExitStatus::Success);
    }
    ctx.repo.layout.check_ref_writer()?;
    if !opt.delete && opt.sign.is_none() {
        opt.sign = Some(
            ctx.repo.config.boolean("tag.gpgsign", false)?
                || (opt.annotate && !explicit_annotate && ctx.repo.config.boolean("tag.forcesignannotated", false)?),
        );
        opt.annotate |= opt.sign == Some(true);
    }
    match ctx.repo.layout.format {
        Format::Sha1 => change::<Sha1>(ctx, &opt),
        Format::Sha256 => change::<Sha256>(ctx, &opt),
    }
}

fn verify<H: HashKind>(
    ctx: &mut Context<'_>,
    names: &[&[u8]],
    mut format: Option<&mut crate::verify_signature::VerifiedFormat<'_>>,
) -> Result<ExitStatus> {
    crate::signature::check_verification(ctx)?;
    let store = revision::refs::<H>(&ctx.repo.layout)?;
    let objects = ctx.objects::<H>()?;
    let mut result = ExitStatus::Success;
    let mut raw = Vec::new();
    for &name in names {
        let full = [b"refs/tags/".as_slice(), name].concat();
        let Some(id) = store.resolve(RefName::new(&full)?)?.id else {
            eprintln!("error: tag '{}' not found.", String::from_utf8_lossy(name));
            result = ExitStatus::Failure;
            continue;
        };
        let kind = objects.read(&id, &mut raw)?;
        if kind != ObjectKind::Tag {
            eprintln!(
                "error: {}: cannot verify a non-tag object of type {}.",
                String::from_utf8_lossy(name),
                kind.name()
            );
            result = ExitStatus::Failure;
            continue;
        }
        if !crate::verify_signature::verify_tag(ctx, &raw, format.is_none(), false, name, id, format.as_deref_mut())? {
            result = ExitStatus::Failure;
        }
    }
    Ok(result)
}

/// Replacement objects can turn a DAG into a cycle. A tag containment
/// walk must distinguish a shared, completed ancestor from a back edge.
pub(crate) fn contains<H: HashKind>(
    history: &mut fori_history::History<'_, H>,
    tip: Id<H>,
    target: Id<H>,
) -> Result<bool> {
    let target = history.position(target)?;
    let floor = history.get(target)?.generation;
    let mut stack = vec![(history.position(tip)?, false)];
    let mut finished = std::collections::HashMap::new();
    while let Some((pos, leaving)) = stack.pop() {
        if pos == target {
            return Ok(true);
        }
        if leaving {
            finished.insert(pos, true);
            continue;
        }
        match finished.get(&pos) {
            Some(true) => continue,
            Some(false) => return Err(Error::invalid("commit ancestry contains a cycle")),
            None => (),
        }
        let node = history.get(pos)?;
        if node.generation < floor {
            continue;
        }
        finished.insert(pos, false);
        stack.push((pos, true));
        stack.extend(node.parents.iter().rev().map(|&parent| (parent, false)));
    }
    Ok(false)
}

fn list(ctx: &mut Context<'_>, opt: Options<'_>) -> Result<ExitStatus> {
    if opt.filters.is_empty() && ctx.repo.config.get("tag.sort").is_none() {
        return match ctx.repo.layout.format {
            Format::Sha1 => plain::<Sha1>(ctx, &opt),
            Format::Sha256 => plain::<Sha256>(ctx, &opt),
        };
    }
    let mut listing = Listing::new(&opt);
    listing.columns = opt.columns(ctx)?;
    let mut args = vec![OsString::from("--format=%(refname:strip=2)")];
    for sort in ctx.repo.config.all("tag.sort").flatten() {
        args.push(OsString::from_vec([b"--sort=".as_slice(), sort].concat()));
    }
    args.extend(opt.filters);
    for_each_ref::tags(ctx, &args, listing)
}

// A tag glob matches the whole short name, including slashes. Unlike
// for-each-ref a literal does not also select the subtree below it.
pub(crate) struct Listing {
    pub(crate) columns: Option<crate::column::Mode>,
    patterns: Vec<fori_repo::Pattern>,
    lines: usize,
    raw: Vec<u8>,
}
impl Listing {
    fn new(opt: &Options<'_>) -> Self {
        Self {
            columns: None,
            patterns: opt.names.iter().map(|p| fori_repo::Pattern::new(p, false, opt.ignore_case)).collect(),
            lines: if opt.filters.iter().any(|a| a == "--format") { 0 } else { opt.lines },
            raw: Vec::new(),
        }
    }
    pub(crate) fn accepts(&self, full: &[u8]) -> bool {
        full.strip_prefix(b"refs/tags/")
            .is_some_and(|name| self.patterns.is_empty() || self.patterns.iter().any(|p| p.matches(name)))
    }
    pub(crate) fn append<H: HashKind>(
        &mut self,
        objects: &ObjectStore<H>,
        id: Id<H>,
        line: &mut Vec<u8>,
    ) -> Result<()> {
        if self.lines == 0 {
            return Ok(());
        }
        let width = std::str::from_utf8(line).map_or(line.len(), |s| s.chars().count());
        line.extend(std::iter::repeat_n(b' ', 15usize.saturating_sub(width) + 1));
        let msg = match objects.read(&id, &mut self.raw)? {
            ObjectKind::Commit => fori_history::Commit::<H>::parse(&self.raw)?.message(),
            ObjectKind::Tag => {
                let tag = fori_history::Tag::<H>::parse(&self.raw)?;
                let message = tag.message();
                let signature_len =
                    tag.signatures().find(|(_, span)| span.end == self.raw.len()).map_or(0, |(_, span)| span.len());
                message.get(..message.len().saturating_sub(signature_len)).unwrap_or_default()
            }
            _ => b"".as_slice(),
        };
        for_each_ref::object::message_lines(msg, self.lines, line);
        Ok(())
    }
}

impl Options<'_> {
    fn columns(&self, ctx: &Context<'_>) -> Result<Option<crate::column::Mode>> {
        let mode = crate::column::Mode::listing(&ctx.repo.config, b"tag", self.column)?;
        if self.lines != 0 && self.column.is_some() && mode.is_some() {
            return Err(Error::invalid("--column and -n are incompatible"));
        }
        Ok(mode.filter(|_| self.lines == 0))
    }
}

fn plain<H: HashKind>(ctx: &mut Context<'_>, opt: &Options<'_>) -> Result<ExitStatus> {
    let store = revision::refs::<H>(&ctx.repo.layout)?;
    let objects = (opt.lines != 0).then(|| ctx.objects::<H>()).transpose()?;
    let mode = opt.columns(ctx)?;
    let mode = mode.filter(|_| opt.lines == 0);
    let mut columns = Vec::new();
    let mut listing = Listing::new(opt);
    let mut line = Vec::new();
    crate::ranges::ref_pages(&*store, b"refs/tags/", |page| {
        for row in page.rows() {
            let Some(name) = row.name.strip_prefix(b"refs/tags/") else { continue };
            if !listing.accepts(row.name) {
                continue;
            }
            if mode.is_some() {
                columns.push(name.to_vec());
                continue;
            }
            line.clear();
            line.extend_from_slice(name);
            if let Some(objects) = &objects {
                listing.append(objects, row.id, &mut line)?;
            }
            line.push(b'\n');
            ctx.out.write_all(&line).map_err(crate::output_error)?;
        }
        Ok(())
    })?;
    if let Some(mode) = mode {
        mode.print(&columns, ctx.out, 2)?;
    }
    Ok(ExitStatus::Success)
}

fn change<H: HashKind>(ctx: &mut Context<'_>, opt: &Options<'_>) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    let objects = ctx.objects::<H>()?;
    let mut status = ExitStatus::Success;
    let mut deletes = Vec::new();
    let mut observed = Vec::new();
    let mut output = Vec::new();
    if !opt.delete && opt.names.len() > 2 {
        return Ok(ExitStatus::Usage);
    }
    refs::log_policy(ctx)?;
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    for &tag in &opt.names {
        let full = [b"refs/tags/".as_slice(), tag].concat();
        let invalid = || Error::invalid(format!("'{}' is not a valid tag name.", String::from_utf8_lossy(tag)));
        if !opt.delete && (tag == b"HEAD" || tag.starts_with(b"-")) {
            return Err(invalid());
        }
        let name = RefName::new(&full).map_err(|_| invalid())?;
        let old = match store.read(name)? {
            Some(Target::Direct(id, _)) => Some(id),
            Some(Target::Symbolic(_)) => return Err(Error::unsupported("symbolic tag")),
            None => None,
        };
        let (new, action) = if opt.delete {
            let Some(id) = old else {
                eprintln!("error: tag '{}' not found.", String::from_utf8_lossy(tag));
                status = ExitStatus::Failure;
                continue;
            };
            observed.push(id);
            deletes.push(refs::UnconditionalDelete(full));
            (None, b"Deleted tag '".as_slice())
        } else {
            if old.is_some() && !opt.force {
                return Err(Error::invalid(format!("tag '{}' already exists", String::from_utf8_lossy(tag))));
            }
            let target = opt.names.get(1).copied().unwrap_or(b"HEAD");
            let id = revision::resolve::<H>(ctx, target)?.id;
            let kind = objects.header(&id)?.0;
            let log = log_message(ctx, &objects, id, kind)?;
            let advise =
                opt.annotate && kind == ObjectKind::Tag && ctx.repo.config.boolean("advice.nestedtag", true)?;
            let new = if opt.annotate { annotated(ctx, opt, &objects, tag, id, kind, old)? } else { id };
            if advise {
                eprintln!(
                    concat!(
                        "hint: You have created a nested tag. The object referred to by your new tag is\n",
                        "hint: already a tag. If you meant to tag the object that it points to, use:\nhint:\n",
                        "hint: \tgit tag -f {} {}^{{}}\n",
                        "hint: Disable this message with \"git config set --global advice.nestedTag false\""
                    ),
                    String::from_utf8_lossy(tag),
                    String::from_utf8_lossy(target)
                );
            }
            let edit = Edit {
                name,
                expected: old.map_or(Expected::Missing, Expected::Direct),
                change: Change::Set(new),
                follow: Follow::NoDeref,
                message: &log,
            };
            refs::publish_named(ctx, &*store, edit, opt.log)?;
            if opt.edit || (opt.annotate && opt.messages.is_empty() && opt.file.is_none()) {
                crate::effects::message::Message::discard_tag(ctx);
            }
            (Some(new), b"Updated tag '".as_slice())
        };
        if let Some(id) = old
            && new != Some(id)
        {
            let hex = id.hex();
            let short = revision::abbreviated(&objects, id, &hex, minimum)?;
            output.push([action, tag, b"' (was ", short, b")"].concat());
        }
        if !opt.delete {
            break;
        }
    }
    // Keep the deletion hook's null old ID, but compare every raw tag under lock.
    if !refs::delete_names(ctx, &*store, &deletes, || {
        for (name, expected) in deletes.iter().zip(observed) {
            if !matches!(store.read(RefName::new(&name.0)?)?, Some(Target::Direct(id, _)) if id == expected) {
                return Err(Error::invalid("tag changed during deletion"));
            }
        }
        Ok(())
    })? {
        return Ok(ExitStatus::Failure);
    }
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
    }
    if !opt.trailers.is_empty() {
        crate::mail::commit_trailers(config, &opt.trailers, &mut raw)?;
    }
    if opt.edit || !given {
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
    if opt.sign == Some(true) {
        let signature = crate::signature::sign(ctx, &body, opt.signing_key)?;
        body.extend_from_slice(&signature);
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
