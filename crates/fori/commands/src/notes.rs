//! Notes are ordinary blob entries in a tree reached through a commit. Keep
//! the previous commit as both parent and expected value at publication.
use crate::{Context, ExitStatus, config::editor, effects::refs, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, Target};
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, BufRead, Read, Write},
    os::unix::ffi::OsStrExt,
};

pub(crate) mod cache;
mod conflict;
mod merge;
pub(crate) mod rewrite;
mod tree;
use tree::load;

#[derive(Default)]
struct Options<'a> {
    action: &'a [u8],
    operands: Vec<&'a [u8]>,
    parts: Vec<Part<'a>>,
    edit: bool,
    force: bool,
    ignore_missing: bool,
    allow_empty: bool,
    stdin: bool,
    rewrite: Option<&'a [u8]>,
    dry_run: bool,
    verbose: bool,
    strip: Option<bool>,
    separator: Option<&'a [u8]>,
}
enum Part<'a> {
    Text(&'a [u8]),
    File(&'a [u8]),
    Blob(&'a [u8]),
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut it = args.iter().map(|s| s.as_bytes()).peekable();
    let mut name = None;
    while let Some(arg) = it.next_if(|a| a.starts_with(b"--ref=") || *a == b"--ref") {
        let arg =
            arg.strip_prefix(b"--ref=").or_else(|| it.next()).ok_or_else(|| Error::invalid("missing notes ref"))?;
        name = Some(if arg.starts_with(b"refs/notes/") {
            arg.to_vec()
        } else if arg.starts_with(b"notes/") {
            [b"refs/".as_slice(), arg].concat()
        } else {
            [b"refs/notes/".as_slice(), arg].concat()
        });
    }
    let name = name.or_else(|| env::var_os("GIT_NOTES_REF").map(|s| s.as_bytes().to_vec()));
    let name = name.as_deref().or_else(|| ctx.repo.config.get("core.notesref")).unwrap_or(b"refs/notes/commits");
    let action = it.next().unwrap_or(b"list");
    if action == b"get-ref" && it.peek().is_none() {
        let name = name.to_vec();
        ctx.line(&name)?;
        return Ok(ExitStatus::Success);
    }
    if !name.starts_with(b"refs/notes/") {
        return Err(Error::invalid("refusing to operate outside refs/notes/"));
    }
    if action == b"merge" {
        let name = name.to_vec();
        return match ctx.repo.layout.format {
            Format::Sha1 => merge::run::<Sha1>(ctx, &name, it),
            Format::Sha256 => merge::run::<Sha256>(ctx, &name, it),
        };
    }
    if !matches!(action, b"list" | b"show" | b"add" | b"append" | b"edit" | b"copy" | b"remove" | b"prune") {
        eprintln!("error: unknown subcommand: `{}'", String::from_utf8_lossy(action));
        return Ok(ExitStatus::Usage);
    }
    let mut opts = Options { action, separator: Some(b"\n"), ..Options::default() };
    while let Some(arg) = it.next() {
        match arg {
            b"--" | b"--end-of-options" => {
                opts.operands.extend(it);
                break;
            }
            b"--force" | b"-f" if matches!(action, b"add" | b"copy") => opts.force = true,
            b"--dry-run" | b"-n" if action == b"prune" => opts.dry_run = true,
            b"--verbose" | b"-v" if action == b"prune" => opts.verbose = true,
            b"--stdin" if matches!(action, b"copy" | b"remove") => opts.stdin = true,
            _ if action == b"copy" && (arg == b"--for-rewrite" || arg.starts_with(b"--for-rewrite=")) => {
                let Some(cmd) = arg.strip_prefix(b"--for-rewrite=").or_else(|| it.next()) else {
                    return Ok(ExitStatus::Usage);
                };
                opts.rewrite = Some(cmd);
                opts.stdin = true;
            }
            b"--stripspace" | b"--no-stripspace" if matches!(action, b"add" | b"append" | b"edit") => {
                opts.strip = Some(arg == b"--stripspace")
            }
            b"--separator" | b"--no-separator" if matches!(action, b"add" | b"append") => {
                opts.separator = (arg == b"--separator").then_some(b"\n")
            }
            _ if arg.starts_with(b"--separator=") && matches!(action, b"add" | b"append") => {
                opts.separator = arg.strip_prefix(b"--separator=")
            }
            b"--ignore-missing" if action == b"remove" => opts.ignore_missing = true,
            b"--allow-empty" if matches!(action, b"add" | b"append" | b"edit") => opts.allow_empty = true,
            b"-e" | b"--edit" if matches!(action, b"add" | b"append") => opts.edit = true,
            b"-m" | b"--message" | b"-F" | b"--file" | b"-C" | b"--reuse-message" | b"-c" | b"--reedit-message"
                if matches!(action, b"add" | b"append") =>
            {
                let Some(value) = it.next() else { return Ok(ExitStatus::Usage) };
                opts.edit |= matches!(arg, b"-c" | b"--reedit-message");
                opts.parts.push(match arg {
                    b"-m" | b"--message" => Part::Text(value),
                    b"-F" | b"--file" => Part::File(value),
                    _ => Part::Blob(value),
                });
            }
            [b'-', option @ (b'm' | b'F' | b'C' | b'c'), value @ ..] if matches!(action, b"add" | b"append") => {
                opts.edit |= *option == b'c';
                opts.parts.push(match option {
                    b'm' => Part::Text(value),
                    b'F' => Part::File(value),
                    _ => Part::Blob(value),
                });
            }
            [b'-', b'-', option @ ..] => {
                eprintln!("error: unknown option `{}'", String::from_utf8_lossy(option));
                return crate::help::usage_error(b"notes");
            }
            [b'-', option, ..] => {
                eprintln!("error: unknown switch `{}'", char::from(*option));
                return crate::help::usage_error(b"notes");
            }
            _ => opts.operands.push(arg),
        }
    }
    let max = match action {
        b"prune" => 0,
        b"copy" if opts.stdin => 0,
        b"copy" => match opts.operands.len() {
            0 => {
                eprintln!("error: too few arguments");
                return Ok(ExitStatus::Usage);
            }
            1 => {
                opts.operands.push(b"HEAD");
                2
            }
            _ => 2,
        },
        b"remove" => usize::MAX,
        _ => 1,
    };
    if opts.operands.len() > max {
        eprintln!("error: too many arguments");
        return Ok(ExitStatus::Usage);
    }
    let mut input = Vec::new();
    if action == b"remove" && opts.stdin {
        io::stdin().read_to_end(&mut input).map_err(|e| Error::io("read notes input", "stdin", e))?;
        opts.operands
            .extend(input.split_inclusive(|&b| b == b'\n').map(|line| line.strip_suffix(b"\n").unwrap_or(line)));
        if opts.operands.is_empty() {
            return Ok(ExitStatus::Success);
        }
    }
    let name = name.to_vec();
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, &name, opts),
        Format::Sha256 => execute::<Sha256>(ctx, &name, opts),
    }
}

type Notes<H> = BTreeMap<Id<H>, Id<H>>;

fn blob<H: HashKind>(objects: &ObjectStore<H>, id: Id<H>) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    if objects.read(&id, &mut raw)? != ObjectKind::Blob {
        return Err(Error::invalid("expected notes blob"));
    }
    Ok(raw)
}

fn message<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    opts: &Options<'_>,
    previous: Option<Id<H>>,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(old) = previous
        && (opts.action == b"append" || opts.parts.is_empty())
    {
        bytes = blob(objects, old)?;
    }
    let separator = |buf: &mut Vec<u8>| {
        if let Some(sep) = opts.separator {
            buf.extend_from_slice(sep);
            if !sep.ends_with(b"\n") {
                buf.push(b'\n');
            }
        }
    };
    let mut append = Vec::new();
    for part in &opts.parts {
        if !append.is_empty() {
            separator(&mut append);
        }
        match part {
            Part::Text(s) => append.extend_from_slice(s),
            Part::File(file) => {
                let mut raw = Vec::new();
                if *file == b"-" {
                    io::stdin().read_to_end(&mut raw).map_err(|e| Error::io("read", "stdin", e))?;
                } else {
                    let path = ctx.cwd.join(OsStr::from_bytes(file));
                    raw = fs::read(&path).map_err(|e| Error::io("read note", path, e))?;
                }
                append.extend_from_slice(&raw);
            }
            Part::Blob(spec) => append.extend_from_slice(&blob(objects, revision::resolve::<H>(ctx, spec)?.id)?),
        }
        // Each -m/-F cleans the whole accumulated buffer, including a prior -C.
        if opts.strip.unwrap_or(!matches!(part, Part::Blob(_))) {
            let raw = std::mem::take(&mut append);
            editor::strip(&raw, None, &mut append);
        }
    }
    if opts.edit || opts.parts.is_empty() {
        let comment = editor::comment(ctx)?;
        let mut template = if opts.parts.is_empty() && opts.action != b"append" {
            std::mem::take(&mut bytes)
        } else {
            std::mem::take(&mut append)
        };
        template.push(b'\n');
        template.extend_from_slice(comment);
        template.extend_from_slice(b" Write a note below. Lines starting with the comment character are ignored.\n");
        let edited = editor::edit(ctx, "NOTES_EDITMSG", &template)?;
        if opts.strip == Some(false) {
            append = edited;
        } else {
            editor::strip(&edited, Some(comment), &mut append);
        }
        crate::effects::message::Message::discard_note(ctx);
    }
    if !bytes.is_empty() && !append.is_empty() {
        separator(&mut bytes);
    }
    bytes.extend_from_slice(&append);
    Ok(bytes)
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, spec: &[u8], opts: Options<'_>) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    let objects = ctx.objects::<H>()?;
    if let Some(cmd) = opts.rewrite {
        let cmd = std::str::from_utf8(cmd).map_err(|_| Error::unsupported("notes rewrite command encoding"))?;
        let key = format!("notes.rewrite.{}", cmd.to_ascii_lowercase());
        if !ctx.repo.config.boolean(&key, true)? {
            return Ok(ExitStatus::Success);
        }
        let rewrite = rewrite::Rewrite::prepare(ctx, &*store, &objects, &key)?;
        if !rewrite.is_empty() {
            let mut mappings = Vec::new();
            copy_input::<H>(ctx, |_, _, source, target| {
                writeln!(mappings, "{source} {target}").map_err(crate::output_error)
            })?;
            rewrite.publish(ctx, &*store, &objects, &mappings, "Notes added by 'git notes copy'")?;
        }
        return Ok(ExitStatus::Success);
    }
    let name = RefName::new(spec);
    let parent = match name.as_ref() {
        Ok(&key) => match store.read(key)? {
            Some(Target::Direct(id, _)) => Some(id),
            None => None,
            _ => return Err(Error::unsupported("symbolic notes ref")),
        },
        Err(_) if matches!(opts.action, b"show" | b"list") => Some(revision::resolve::<H>(ctx, spec)?.id),
        Err(_) => return Err(Error::invalid("invalid notes reference")),
    };
    let (mut notes, other) = tree::contents(&objects, parent)?;
    if opts.action == b"list" && opts.operands.is_empty() {
        for (object, note) in notes {
            writeln!(ctx.out, "{note} {object}").map_err(crate::output_error)?;
        }
        return Ok(ExitStatus::Success);
    }
    let arg = opts.operands.last().copied().unwrap_or(b"HEAD");
    if matches!(opts.action, b"list" | b"show") {
        let target = revision::parse_arg::<H>(ctx, arg, revision::ambiguity::Hint::Any, true, &mut false)
            .map_err(|err| {
                if revision::unresolved_operand(&err) {
                    Error::invalid(format!("failed to resolve '{}' as a valid ref.", String::from_utf8_lossy(arg)))
                } else {
                    err
                }
            })?
            .id;
        let Some(&note) = notes.get(&target) else {
            eprintln!("error: no note found for object {target}.");
            return Ok(ExitStatus::Failure);
        };
        if opts.action == b"list" {
            ctx.line(note.hex().as_bytes())?;
        } else {
            return crate::log::show(ctx, &[note.hex().as_str().into()]);
        }
        return Ok(ExitStatus::Success);
    }
    if ctx.repo.config.get("i18n.commitencoding").is_some_and(|e| !e.eq_ignore_ascii_case(b"UTF-8")) {
        return Err(Error::unsupported("notes commit encoding"));
    }
    let name = name?;
    refs::log_policy(ctx)?;
    // Only creating the notes commit requires a strict identity. Reject
    // unsupported settings up front, but defer an absent identity until
    // after the notes tree, as in notes-utils.c:create_notes_commit.
    let identity = ctx.repo.config.author().and_then(|author| Ok((author, ctx.repo.config.committer()?)));
    let identity = match identity {
        Err(e) if matches!(e.reason(), fori_core::Reason::Unsupported(_)) => return Err(e),
        result => result,
    };
    let mut status = ExitStatus::Success;
    let mut action = opts.action;
    let removed = if action == b"prune" {
        if ctx.repo.config.get("extensions.partialclone").is_some() {
            return Err(Error::unsupported("notes prune in partial clone"));
        }
        let mut stale = Vec::new();
        for id in notes.keys().rev() {
            if !objects.contains(id)? {
                stale.push(*id);
            }
        }
        if stale.is_empty() {
            return Ok(status);
        }
        for id in stale {
            if opts.dry_run || opts.verbose {
                ctx.line(id.hex().as_bytes())?;
            }
            notes.remove(&id);
        }
        if opts.dry_run {
            return Ok(status);
        }
        true
    } else if opts.stdin && action == b"copy" {
        let (changed, result) = copy_stream(ctx, &mut notes, opts.force)?;
        if !changed {
            return Ok(result);
        }
        status = result;
        false
    } else if action == b"remove" {
        let mut changed = false;
        let mut failed = false;
        for spec in opts.operands.iter().copied().chain(opts.operands.is_empty().then_some(b"HEAD".as_slice())) {
            let label = String::from_utf8_lossy(spec);
            let object = match revision::resolve::<H>(ctx, spec) {
                Ok(rev) => rev.id,
                Err(err) if revision::unresolved_operand(&err) => {
                    eprintln!("error: Failed to resolve '{label}' as a valid ref.");
                    failed = true;
                    continue;
                }
                Err(err) => return Err(err),
            };
            if notes.remove(&object).is_some() {
                eprintln!("Removing note for object {label}");
                changed = true;
            } else {
                eprintln!("Object {label} has no note");
                failed |= !opts.ignore_missing;
            }
        }
        if failed || !changed {
            return Ok(if failed { ExitStatus::Failure } else { ExitStatus::Success });
        }
        true
    } else {
        let target = revision::resolve::<H>(ctx, arg)?.id;
        let previous = notes.get(&target).copied();
        if action == b"add" && opts.parts.is_empty() && previous.is_some() && !opts.force {
            action = b"edit";
        }
        if previous.is_some() && matches!(action, b"add" | b"copy") {
            if !opts.force {
                eprintln!(
                    "error: Cannot {} notes. Found existing notes for object {target}. Use '-f' to overwrite existing notes",
                    String::from_utf8_lossy(action)
                );
                return Ok(ExitStatus::Failure);
            }
            eprintln!("Overwriting existing notes for object {target}");
        }
        match action {
            b"copy" => {
                let src = revision::resolve::<H>(
                    ctx,
                    opts.operands.first().ok_or_else(|| Error::invalid("missing source"))?,
                )?
                .id;
                let Some(&note) = notes.get(&src) else {
                    eprintln!("error: missing notes on source object {src}. Cannot copy.");
                    return Ok(ExitStatus::Failure);
                };
                notes.insert(target, note);
                false
            }
            _ => {
                let data = message(ctx, &objects, &opts, previous)?;
                if data.is_empty() && !opts.allow_empty {
                    eprintln!("Removing note for object {target}");
                    if notes.remove(&target).is_none() {
                        return Ok(ExitStatus::Success);
                    }
                    true
                } else {
                    notes.insert(target, objects.write(ObjectKind::Blob, &data)?);
                    false
                }
            }
        }
    };
    let verb = if removed { "removed" } else { "added" };
    let subject = format!("Notes {verb} by 'git notes {}'", String::from_utf8_lossy(action));
    let (author, committer) = match identity {
        Ok(pair) => pair,
        Err(e) => {
            tree::write_all(&objects, notes, other)?;
            return Err(e);
        }
    };
    let tree = tree::write_all(&objects, notes, other)?;
    publish(ctx, &*store, &objects, (name, parent), tree, &subject, (&author, &committer))?;
    Ok(status)
}

fn publish<H: HashKind>(
    ctx: &Context<'_>,
    store: &dyn fori_refs::RefStore<H>,
    objects: &ObjectStore<H>,
    (name, parent): (RefName<'_>, Option<Id<H>>),
    tree: Id<H>,
    subject: &str,
    (author, committer): (&[u8], &[u8]),
) -> Result<()> {
    let mut raw = fori_history::encode_commit(tree, parent.as_slice(), author, committer, subject.as_bytes());
    raw.push(b'\n');
    let id = objects.write(ObjectKind::Commit, &raw)?;
    let log = format!("notes: {subject}");
    let edit = Edit {
        name,
        expected: parent.map_or(Expected::Missing, Expected::Id),
        change: Change::Set(id),
        follow: Follow::NoDeref,
        message: log.as_bytes(),
    };
    refs::publish_as(ctx, store, &[edit], committer)
}

fn copy_input<H: HashKind>(
    ctx: &Context<'_>,
    mut copy: impl FnMut(&[u8], &[u8], Id<H>, Id<H>) -> Result<()>,
) -> Result<()> {
    for line in io::stdin().lock().split(b'\n') {
        let line = line.map_err(|e| Error::io("read notes input", "stdin", e))?;
        let mut fields = line.split(|&c| c == b' ').map(<[u8]>::trim_ascii);
        let (Some(from), Some(to)) = (fields.next(), fields.next()) else {
            return Err(Error::invalid("malformed notes input"));
        };
        let resolve = |arg: &[u8]| {
            revision::resolve::<H>(ctx, arg).map(|r| r.id).map_err(|_| {
                Error::invalid(format!("failed to resolve '{}' as a valid ref.", String::from_utf8_lossy(arg)))
            })
        };
        copy(from, to, resolve(from)?, resolve(to)?)?;
    }
    Ok(())
}

fn copy_stream<H: HashKind>(ctx: &Context<'_>, notes: &mut Notes<H>, force: bool) -> Result<(bool, ExitStatus)> {
    let mut changed = false;
    let mut status = ExitStatus::Success;
    copy_input::<H>(ctx, |from, to, source, target| {
        if !force && notes.contains_key(&target) {
            eprintln!(
                "error: failed to copy notes from '{}' to '{}'",
                String::from_utf8_lossy(from),
                String::from_utf8_lossy(to)
            );
            status = ExitStatus::Failure;
        } else if let Some(&note) = notes.get(&source) {
            notes.insert(target, note);
            changed = true;
        } else {
            changed |= notes.remove(&target).is_some();
        }
        Ok(())
    })?;
    Ok((changed, status))
}
