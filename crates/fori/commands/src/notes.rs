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

#[derive(Default)]
struct Options<'a> {
    action: &'a [u8],
    operands: Vec<&'a [u8]>,
    parts: Vec<Part<'a>>,
    force: bool,
    ignore_missing: bool,
    allow_empty: bool,
    stdin: bool,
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
    if !matches!(action, b"list" | b"show" | b"add" | b"append" | b"edit" | b"copy" | b"remove" | b"prune") {
        return Err(Error::unsupported("notes subcommand"));
    }
    let mut opts = Options { action, separator: Some(b"\n"), ..Options::default() };
    while let Some(arg) = it.next() {
        match arg {
            b"--" => {
                opts.operands.extend(it);
                break;
            }
            b"--force" | b"-f" if matches!(action, b"add" | b"copy") => opts.force = true,
            b"--dry-run" | b"-n" if action == b"prune" => opts.dry_run = true,
            b"--verbose" | b"-v" if action == b"prune" => opts.verbose = true,
            b"--stdin" if action == b"copy" => opts.stdin = true,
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
            b"-m" | b"--message" | b"-F" | b"--file" | b"-C" | b"--reuse-message"
                if matches!(action, b"add" | b"append") =>
            {
                let Some(value) = it.next() else { return Ok(ExitStatus::Usage) };
                opts.parts.push(match arg {
                    b"-m" | b"--message" => Part::Text(value),
                    b"-F" | b"--file" => Part::File(value),
                    _ => Part::Blob(value),
                });
            }
            [b'-', option @ (b'm' | b'F' | b'C'), value @ ..] if matches!(action, b"add" | b"append") => {
                opts.parts.push(match option {
                    b'm' => Part::Text(value),
                    b'F' => Part::File(value),
                    _ => Part::Blob(value),
                });
            }
            arg if arg.starts_with(b"-") => return Err(Error::unsupported("notes option")),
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
    let name = name.to_vec();
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, &name, opts),
        Format::Sha256 => execute::<Sha256>(ctx, &name, opts),
    }
}

type Notes<H> = BTreeMap<Id<H>, Id<H>>;
fn load<H: HashKind>(store: &ObjectStore<H>, parent: Option<Id<H>>) -> Result<Notes<H>> {
    let mut notes = Notes::new();
    let Some(parent) = parent else { return Ok(notes) };
    let mut raw = Vec::new();
    let tree = revision::tree(store, parent, &mut raw)?;
    if store.read(&tree, &mut raw)? != ObjectKind::Tree {
        return Err(Error::corrupt("expected notes tree"));
    }
    for row in fori_diff::TreeIter::<H>::new(&raw) {
        let row = row?;
        let Some(target) = Id::from_hex(row.name) else { return Err(Error::unsupported("non-flat notes tree")) };
        if row.item.mode != 0o100644
            || target.hex().as_bytes() != row.name
            || notes.insert(target, row.item.id).is_some()
        {
            return Err(Error::unsupported("nonstandard notes tree"));
        }
    }
    Ok(notes)
}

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
    if opts.parts.is_empty() {
        let comment = editor::comment(ctx)?;
        let mut template = if opts.action == b"append" { Vec::new() } else { std::mem::take(&mut bytes) };
        template.extend_from_slice(b"\n");
        template.extend_from_slice(comment);
        template.extend_from_slice(b" Write a note below. Lines starting with the comment character are ignored.\n");
        let edited = editor::edit(ctx, "NOTES_EDITMSG", &template)?;
        if opts.strip == Some(false) {
            append = edited;
        } else {
            editor::strip(&edited, Some(comment), &mut append);
        }
        let _ = fs::remove_file(ctx.repo.layout.git_dir.join("NOTES_EDITMSG"));
    }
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
    if !bytes.is_empty() && !append.is_empty() {
        separator(&mut bytes);
    }
    bytes.extend_from_slice(&append);
    Ok(bytes)
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, spec: &[u8], opts: Options<'_>) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    let objects = ctx.objects::<H>()?;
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
    let mut notes = load(&objects, parent)?;
    if opts.action == b"list" && opts.operands.is_empty() {
        for (object, note) in notes {
            writeln!(ctx.out, "{note} {object}").map_err(crate::output_error)?;
        }
        return Ok(ExitStatus::Success);
    }
    let arg = opts.operands.last().copied().unwrap_or(b"HEAD");
    if matches!(opts.action, b"list" | b"show") {
        let target = revision::resolve::<H>(ctx, arg)?.id;
        let Some(&note) = notes.get(&target) else {
            eprintln!("error: no note found for object {target}.");
            return Ok(ExitStatus::Failure);
        };
        if opts.action == b"list" {
            ctx.line(note.hex().as_bytes())?;
        } else {
            ctx.out.write_all(&blob(&objects, note)?).map_err(crate::output_error)?;
        }
        return Ok(ExitStatus::Success);
    }
    if ctx.repo.config.get("i18n.commitencoding").is_some_and(|e| !e.eq_ignore_ascii_case(b"UTF-8")) {
        return Err(Error::unsupported("notes commit encoding"));
    }
    let name = name?;
    refs::log_policy(ctx)?;
    let author = ctx.repo.config.author()?;
    let committer = ctx.repo.config.committer()?;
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
    } else if opts.stdin {
        let (changed, result) = copy_stream(ctx, &mut notes, opts.force)?;
        if !changed {
            return Ok(result);
        }
        status = result;
        false
    } else {
        let target = revision::resolve::<H>(ctx, arg)?.id;
        let previous = notes.get(&target).copied();
        if notes.len() >= 255 && previous.is_none() && opts.action != b"remove" {
            return Err(Error::unsupported("notes fanout"));
        }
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
            b"remove" => {
                let mut changed = false;
                let mut failed = false;
                for spec in opts.operands.iter().copied().chain(opts.operands.is_empty().then_some(b"HEAD".as_slice()))
                {
                    let object = revision::resolve::<H>(ctx, spec)?.id;
                    let label = String::from_utf8_lossy(spec);
                    if notes.remove(&object).is_some() {
                        eprintln!("Removing note for object {label}");
                        changed = true;
                    } else {
                        eprintln!("Object {label} has no note");
                        failed |= !opts.ignore_missing;
                    }
                }
                if failed {
                    return Ok(ExitStatus::Failure);
                }
                if !changed {
                    return Ok(ExitStatus::Success);
                }
                true
            }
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
    let mut raw = Vec::new();
    for (object, note) in notes {
        raw.extend_from_slice(b"100644 ");
        raw.extend_from_slice(object.hex().as_bytes());
        raw.push(0);
        raw.extend_from_slice(note.as_bytes());
    }
    let tree = objects.write(ObjectKind::Tree, &raw)?;
    let verb = if removed { "removed" } else { "added" };
    let subject = format!("Notes {verb} by 'git notes {}'", String::from_utf8_lossy(action));
    raw.clear();
    writeln!(raw, "tree {tree}").map_err(crate::output_error)?;
    if let Some(parent) = parent {
        writeln!(raw, "parent {parent}").map_err(crate::output_error)?;
    }
    for part in [b"author ".as_slice(), &author, b"\ncommitter ", &committer, b"\n\n", subject.as_bytes(), b"\n"] {
        raw.extend_from_slice(part);
    }
    let id = objects.write(ObjectKind::Commit, &raw)?;
    let log = format!("notes: {subject}");
    let edit = Edit {
        name,
        expected: parent.map_or(Expected::Missing, Expected::Id),
        change: Change::Set(id),
        follow: Follow::NoDeref,
        message: log.as_bytes(),
    };
    refs::publish_as(ctx, &*store, &[edit], &committer)?;
    Ok(status)
}

fn copy_stream<H: HashKind>(ctx: &Context<'_>, notes: &mut Notes<H>, force: bool) -> Result<(bool, ExitStatus)> {
    let mut changed = false;
    let mut status = ExitStatus::Success;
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
        let source = resolve(from)?;
        let target = resolve(to)?;
        if !force && notes.contains_key(&target) {
            eprintln!(
                "error: failed to copy notes from '{}' to '{}'",
                String::from_utf8_lossy(from),
                String::from_utf8_lossy(to)
            );
            status = ExitStatus::Failure;
        } else if let Some(&note) = notes.get(&source) {
            if notes.len() >= 255 && !notes.contains_key(&target) {
                return Err(Error::invalid("notes input exceeds flat tree limit"));
            }
            notes.insert(target, note);
            changed = true;
        } else {
            changed |= notes.remove(&target).is_some();
        }
    }
    Ok((changed, status))
}
