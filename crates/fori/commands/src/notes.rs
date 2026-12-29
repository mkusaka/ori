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
    io::{self, Read, Write},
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
    if !matches!(action, b"list" | b"show" | b"add" | b"append" | b"edit" | b"copy" | b"remove") {
        return Err(Error::unsupported("notes subcommand"));
    }
    let mut opts = Options { action, ..Options::default() };
    while let Some(arg) = it.next() {
        match arg {
            b"--" => {
                opts.operands.extend(it);
                break;
            }
            b"--force" | b"-f" if matches!(action, b"add" | b"copy") => opts.force = true,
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
    if action == b"copy" && opts.operands.len() != 2
        || !matches!(action, b"copy" | b"remove") && opts.operands.len() > 1
    {
        return Ok(ExitStatus::Usage);
    }
    let name = name.to_vec();
    let key = RefName::new(&name)?;
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, key, opts),
        Format::Sha256 => execute::<Sha256>(ctx, key, opts),
    }
}

type Notes<H> = BTreeMap<Id<H>, Id<H>>;
fn load<H: HashKind>(store: &ObjectStore<H>, parent: Option<Id<H>>) -> Result<Notes<H>> {
    let mut notes = Notes::new();
    let Some(parent) = parent else { return Ok(notes) };
    let mut raw = Vec::new();
    if store.read(&parent, &mut raw)? != ObjectKind::Commit {
        return Err(Error::corrupt("expected notes commit"));
    }
    let tree = fori_history::Commit::<H>::parse(&raw)?.tree;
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
    let mut append = Vec::new();
    if opts.parts.is_empty() {
        let comment = editor::comment(ctx)?;
        let mut template = if opts.action == b"append" { Vec::new() } else { std::mem::take(&mut bytes) };
        template.extend_from_slice(b"\n");
        template.extend_from_slice(comment);
        template.extend_from_slice(b" Write a note below. Lines starting with the comment character are ignored.\n");
        let edited = editor::edit(ctx, "NOTES_EDITMSG", &template)?;
        editor::strip(&edited, Some(comment), &mut append);
    }
    for part in &opts.parts {
        if !append.is_empty() {
            append.push(b'\n');
        }
        match part {
            Part::Text(s) => editor::strip(s, None, &mut append),
            Part::File(file) => {
                let mut raw = Vec::new();
                if *file == b"-" {
                    io::stdin().read_to_end(&mut raw).map_err(|e| Error::io("read", "stdin", e))?;
                } else {
                    let path = ctx.cwd.join(OsStr::from_bytes(file));
                    raw = fs::read(&path).map_err(|e| Error::io("read note", path, e))?;
                }
                editor::strip(&raw, None, &mut append);
            }
            Part::Blob(spec) => append.extend_from_slice(&blob(objects, revision::resolve::<H>(ctx, spec)?.id)?),
        }
    }
    if !bytes.is_empty() && !append.is_empty() {
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(&append);
    Ok(bytes)
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, name: RefName<'_>, opts: Options<'_>) -> Result<ExitStatus> {
    let store = refs::store::<H>(ctx)?;
    let objects = ctx.objects::<H>()?;
    let parent = match store.read(name)? {
        Some(Target::Direct(id, _)) => Some(id),
        None => None,
        _ => return Err(Error::unsupported("symbolic notes ref")),
    };
    let mut notes = load(&objects, parent)?;
    if opts.action == b"list" && opts.operands.is_empty() {
        for (object, note) in notes {
            writeln!(ctx.out, "{note} {object}").map_err(crate::output_error)?;
        }
        return Ok(ExitStatus::Success);
    }
    let arg = opts.operands.last().copied().unwrap_or(b"HEAD");
    let target = revision::resolve::<H>(ctx, arg)?.id;
    let previous = notes.get(&target).copied();
    if matches!(opts.action, b"list" | b"show") {
        let Some(note) = previous else {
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
    if notes.len() >= 255 && previous.is_none() && opts.action != b"remove" {
        return Err(Error::unsupported("notes fanout"));
    }
    refs::log_policy(ctx)?;
    let author = ctx.repo.config.author()?;
    let committer = ctx.repo.config.committer()?;
    let mut action = opts.action;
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
    let removed = match action {
        b"remove" => {
            let mut changed = false;
            let mut failed = false;
            for spec in opts.operands.iter().copied().chain(opts.operands.is_empty().then_some(b"HEAD".as_slice())) {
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
            let src =
                revision::resolve::<H>(ctx, opts.operands.first().ok_or_else(|| Error::invalid("missing source"))?)?.id;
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
    Ok(ExitStatus::Success)
}
