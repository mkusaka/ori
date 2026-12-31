use crate::{Context, ExitStatus, config::editor, effects::refs, for_each_ref, revision, revision::ambiguity::Hint};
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
    file: Option<&'a [u8]>,
    cleanup: Option<&'a [u8]>,
    annotate: bool,
    edit: bool,
    sign: Option<bool>,
    signing_key: Option<&'a [u8]>,
    format: Option<&'a [u8]>,
    force: bool,
    log: bool,
    delete: bool,
    lines: Option<i32>,
    columns: crate::refs::Columns,
    sorts: Vec<Vec<u8>>,
}

mod options;
pub(super) use options::usage;

fn usage_error() -> Result<ExitStatus> {
    usage(&mut std::io::stderr().lock(), false)?;
    Ok(ExitStatus::Usage)
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => options::run::<Sha1>(ctx, args),
        Format::Sha256 => options::run::<Sha256>(ctx, args),
    }
}

fn execute<H: HashKind>(
    ctx: &mut Context<'_>,
    mut opt: Options<'_>,
    mode: Option<u8>,
    mut filters: for_each_ref::RefFilters<H>,
) -> Result<ExitStatus> {
    let predicate = filters.list_option();
    let only_list = opt.lines.map(|_| "-n").or(predicate);
    if !opt.trailers.is_empty() {
        crate::mail::check_commit_trailers(&ctx.repo.config)?;
        opt.annotate = true;
    }
    let explicit_annotate = opt.annotate;
    opt.annotate |= opt.edit || opt.file.is_some() || !opt.messages.is_empty() || opt.sign == Some(true);
    let listing = mode == Some(b'l') || mode.is_none() && (opt.names.is_empty() || only_list.is_some());
    if (mode.is_some() || listing) && (opt.force || opt.annotate) {
        return usage_error();
    }
    let columns = if listing { opt.columns.finish(opt.lines.map(|_| "-n"))? } else { None };
    // Git validates sort keys in every mode, but only after resets and mode conflicts.
    let sorts = opt.sorts.iter().map(|spec| for_each_ref::Sort::parse(spec)).collect::<Result<Vec<_>>>()?;
    if listing {
        if let Some(lines) = opt.lines
            && lines < 0
            && opt.format.is_none()
        {
            return Err(Error::invalid(format!("positive value expected contents:lines={lines}")));
        }
        if opt.format.is_none() && sorts.is_empty() && predicate.is_none() && !filters.ignore_case {
            return plain::<H>(ctx, &opt, columns);
        }
        let mut tags = Listing::new(&opt, filters.ignore_case);
        tags.columns = columns;
        return filters.list(ctx, tags, opt.format.unwrap_or(b"%(refname:strip=2)"), sorts);
    }
    filters.check_action(ctx, &sorts)?;
    if let Some(flag) = only_list {
        return Err(Error::invalid(format!("the '{flag}' option is only allowed in list mode")));
    }
    if mode == Some(b'v') {
        let mut format = opt.format.map(crate::verify_signature::VerifiedFormat::parse).transpose()?;
        let mut output = crate::verify_signature::TagOutput::new(format.is_none(), false);
        let result = verify::<H>(ctx, &opt.names, format.as_mut(), &mut output);
        output.finish(ctx.out)?;
        return result;
    }
    if opt.file.is_some() && !opt.messages.is_empty() {
        return Err(Error::invalid("options '-F' and '-m' cannot be used together"));
    }
    opt.delete = mode == Some(b'd');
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
    change::<H>(ctx, &opt)
}

// Lookup operands are not creation requests. Invalid and dangling names are
// missing, but a store error must still stop the batch before publication.
fn lookup<H: HashKind>(
    store: &dyn fori_refs::RefStore<H>,
    full: &[u8],
    links: &mut Vec<Vec<u8>>,
) -> Result<Option<Id<H>>> {
    let Ok(name) = RefName::new(full) else { return Ok(None) };
    let first = store.read(name)?;
    match first {
        Some(Target::Direct(id, _)) => Ok(Some(id)),
        None => Ok(None),
        Some(Target::Symbolic(_)) => Ok(fori_refs::Resolved::follow(name, first, |next| {
            links.push(next.as_bytes().to_vec());
            store.read(next)
        })?
        .id),
    }
}

// A redirect can preserve both terminal name and ID. Compare every link again
// under the transaction locks, including a dangling chain being filled in.
fn unchanged<H: HashKind>(
    store: &dyn fori_refs::RefStore<H>,
    full: &[u8],
    id: Option<Id<H>>,
    expected: &[Vec<u8>],
) -> Result<()> {
    let mut links = Vec::new();
    if lookup(store, full, &mut links)? != id || links != expected {
        return Err(Error::invalid("tag changed during update"));
    }
    Ok(())
}

fn verify<H: HashKind>(
    ctx: &mut Context<'_>,
    names: &[&[u8]],
    mut format: Option<&mut crate::verify_signature::VerifiedFormat<'_>>,
    output: &mut crate::verify_signature::TagOutput,
) -> Result<ExitStatus> {
    let mut checked = false;
    let store = revision::refs::<H>(&ctx.repo.layout)?;
    let objects = ctx.objects::<H>()?;
    let mut result = ExitStatus::Success;
    let mut raw = Vec::new();
    for &name in names {
        let full = [b"refs/tags/".as_slice(), name].concat();
        let Some(id) = lookup(&*store, &full, &mut Vec::new())? else {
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
        if !checked {
            checked = crate::verify_signature::check_tag_config::<H>(ctx, &raw)?;
        }
        if !crate::verify_signature::verify_tag(ctx, &raw, output, name, id, format.as_deref_mut())? {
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

// A tag glob matches the whole short name, including slashes. Unlike
// for-each-ref a literal does not also select the subtree below it.
pub(crate) struct Listing {
    pub(crate) columns: Option<crate::column::Mode>,
    patterns: Vec<fori_repo::Pattern>,
    lines: usize,
    raw: Vec<u8>,
}
impl Listing {
    fn new(opt: &Options<'_>, ignore_case: bool) -> Self {
        Self {
            columns: None,
            patterns: opt.names.iter().map(|p| fori_repo::Pattern::new(p, false, ignore_case)).collect(),
            lines: if opt.format.is_some() { 0 } else { opt.lines.and_then(|n| usize::try_from(n).ok()).unwrap_or(0) },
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

fn plain<H: HashKind>(
    ctx: &mut Context<'_>,
    opt: &Options<'_>,
    mode: Option<crate::column::Mode>,
) -> Result<ExitStatus> {
    let store = revision::refs::<H>(&ctx.repo.layout)?;
    let objects = opt.lines.filter(|&n| n > 0).map(|_| ctx.objects::<H>()).transpose()?;
    let mut columns = Vec::new();
    let mut listing = Listing::new(opt, false);
    let mut line = Vec::new();
    store.display_pages(b"refs/tags/", &mut |page| {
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
    refs::log_policy(ctx)?;
    let minimum = revision::minimum(&ctx.repo.config, &objects)?;
    for &tag in &opt.names {
        let full = [b"refs/tags/".as_slice(), tag].concat();
        let invalid = || Error::invalid(format!("'{}' is not a valid tag name.", String::from_utf8_lossy(tag)));
        let mut links = Vec::new();
        let prior = lookup(&*store, &full, &mut links);
        let (old, new, action) = if opt.delete {
            let Some(id) = prior? else {
                eprintln!("error: tag '{}' not found.", String::from_utf8_lossy(tag));
                status = ExitStatus::Failure;
                continue;
            };
            observed.push((id, links));
            deletes.push(refs::UnconditionalDelete(full));
            (Some(id), None, b"Deleted tag '".as_slice())
        } else {
            // Snapshot the destination before blocking on -F, but report file,
            // arity and target errors before checking the destination, as Git does.
            let raw = message(ctx, opt)?;
            if opt.names.len() > 2 {
                return Err(Error::invalid("too many arguments"));
            }
            let target = opt.names.get(1).copied().unwrap_or(b"HEAD");
            let mut origins = Vec::new();
            let resolved = revision::parse_watched::<H>(ctx, target, Hint::Any, &mut origins);
            let (origin, _) = resolved.map_err(|error| {
                if revision::is_missing(&error) {
                    Error::invalid(format!("Failed to resolve '{}' as a valid ref.", String::from_utf8_lossy(target)))
                } else {
                    error
                }
            })?;
            let id = origin.id;
            if tag == b"HEAD" || tag.starts_with(b"-") {
                return Err(invalid());
            }
            let name = RefName::new(&full).map_err(|_| invalid())?;
            let old = prior?;
            if old.is_some() && !opt.force {
                return Err(Error::invalid(format!("tag '{}' already exists", String::from_utf8_lossy(tag))));
            }
            if links.iter().any(|link| !link.starts_with(b"refs/tags/")) {
                return Err(Error::unsupported("symbolic tag update outside refs/tags"));
            }
            if let Some(mode) = opt.cleanup
                && !matches!(mode, b"strip" | b"verbatim" | b"whitespace")
            {
                return Err(Error::invalid(format!("Invalid cleanup mode {}", String::from_utf8_lossy(mode))));
            }
            let kind = objects.header(&id)?.0;
            let log = log_message(ctx, &objects, id, kind)?;
            let advise =
                opt.annotate && kind == ObjectKind::Tag && ctx.repo.config.boolean("advice.nestedtag", true)?;
            let new = if opt.annotate { annotated(ctx, opt, &objects, tag, (id, kind), old, raw)? } else { id };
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
            let (expected, follow) = if links.is_empty() {
                (old.map_or(Expected::Missing, Expected::Direct), Follow::NoDeref)
            } else {
                (old.map_or(Expected::Missing, Expected::Id), Follow::Dereference)
            };
            let edit = Edit { name, expected, change: Change::Set(new), follow, message: &log };
            refs::publish_named_with(ctx, &*store, edit, opt.log, || {
                if !links.is_empty() {
                    unchanged(&*store, &full, old, &links)?;
                }
                crate::branch::change::check_origins(ctx, &origins, "tag target changed during creation")
            })?;
            if opt.edit || (opt.annotate && opt.messages.is_empty() && opt.file.is_none()) {
                crate::effects::message::Message::discard_tag(ctx);
            }
            (old, Some(new), b"Updated tag '".as_slice())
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
    if crate::refs::duplicate_deletion(&deletes) {
        return Ok(ExitStatus::Failure);
    }
    // Keep the deletion hook's null old ID.
    if !refs::delete_names(ctx, &*store, &deletes, || {
        for (name, (id, expected)) in deletes.iter().zip(observed) {
            unchanged(&*store, &name.0, Some(id), &expected)?;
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

fn message(ctx: &Context<'_>, opt: &Options<'_>) -> Result<Vec<u8>> {
    Ok(match opt.file {
        Some(b"-") => {
            let mut buf = Vec::new();
            std::io::stdin().read_to_end(&mut buf).map_err(|e| Error::io("read", "stdin", e))?;
            buf
        }
        Some(file) => {
            let path = ctx.cwd.join(OsStr::from_bytes(file));
            fs::read(&path).map_err(|e| {
                let message = e.to_string();
                let reason = message.split_once(" (os error ").map_or(message.as_str(), |(text, _)| text);
                Error::invalid(format!("could not open or read '{}': {reason}", String::from_utf8_lossy(file)))
            })?
        }
        None => {
            // Git inserts a separator only when the accumulated message is nonempty.
            let start = opt.messages.iter().position(|m| !m.is_empty()).unwrap_or(opt.messages.len());
            opt.messages[start..].join(b"\n\n".as_slice())
        }
    })
}

fn annotated<H: HashKind>(
    ctx: &Context<'_>,
    opt: &Options<'_>,
    objects: &ObjectStore<H>,
    tag: &[u8],
    (id, kind): (Id<H>, ObjectKind),
    old: Option<Id<H>>,
    mut raw: Vec<u8>,
) -> Result<Id<H>> {
    let config = &ctx.repo.config;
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
