use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;

use ori_core::config::Config;
use ori_core::ident::{IdentityRole, build_identity};
use ori_core::index::{EntryFlags, Index, IndexEntry};
use ori_core::object::typed::Commit;
use ori_core::object::{GitObject, ObjectKind};
use ori_core::repo::Repository;
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git notes [--ref <notes_ref>] [list [<object>] | add [-f] [-m <msg> | -F <file>] [<object>] | copy <from-object> <to-object> | append [-m <msg> | -F <file>] [<object>] | edit [<object>] | show [<object>] | merge <notes_ref>]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string(None, "ref", "notes-ref", false, "use specified notes ref"),
    Opt::boolean(Some('f'), "force", false, "overwrite existing notes"),
    Opt::string_list(Some('m'), "message", "message", false, "note message"),
    Opt::string(
        Some('F'),
        "file",
        "file",
        false,
        "read note message from file",
    ),
    Opt::string(
        Some('C'),
        "reuse-message",
        "object",
        false,
        "reuse note from object",
    ),
    Opt::string(
        Some('c'),
        "reedit-message",
        "object",
        false,
        "reuse and edit note from object",
    ),
    Opt::boolean(None, "allow-empty", false, "allow an empty note"),
    Opt::boolean(None, "dry-run", false, "do not make changes"),
    Opt::boolean(None, "ignore-missing", false, "ignore missing notes"),
    Opt::boolean(None, "stdin", false, "read object names from stdin"),
    Opt::boolean(None, "verbose", false, "report notes merged"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let Some(subcommand) = parsed
        .arguments
        .first()
        .map(|s| s.to_string_lossy().into_owned())
    else {
        return Err(Error::Usage(format!("{USAGE}\n")));
    };
    let repo = Repository::discover()?;
    let config = Config::read_all(Some(&repo))?;
    let note_ref = parsed
        .value("ref")
        .map(|s| s.to_string_lossy().into_owned())
        .or_else(|| config.value("notes.ref").map(str::to_owned))
        .unwrap_or_else(|| "refs/notes/commits".into());
    let operands = parsed
        .arguments
        .iter()
        .skip(1)
        .map(|s| s.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let target = operands
        .first()
        .map(|s| ori_core::revision::resolve(&repo, s))
        .transpose()?;
    match subcommand.as_str() {
        "get-ref" => {
            println!("{note_ref}");
            Ok(())
        }
        "show" => {
            let oid = target
                .or_else(|| repo.resolve_ref("HEAD").ok())
                .ok_or_else(|| Error::fatal("cannot resolve HEAD"))?;
            let note = read_note(&repo, &note_ref, oid)?
                .ok_or_else(|| Error::Exit(1, format!("error: no note found for object {oid}")))?;
            io::stdout().write_all(&note)?;
            if !note.ends_with(b"\n") {
                println!();
            }
            Ok(())
        }
        "list" => {
            let entries = note_entries(&repo, &note_ref)?;
            let filter = target;
            let mut found = false;
            for (target, note) in entries {
                if filter.is_none_or(|wanted| target == Some(wanted)) {
                    println!(
                        "{} {}",
                        note,
                        target.map(|o| o.to_hex()).unwrap_or_default()
                    );
                    found = true;
                }
            }
            if filter.is_some() && !found {
                return Err(Error::Exit(
                    1,
                    format!(
                        "error: no note found for object {}",
                        operands.first().map(String::as_str).unwrap_or("HEAD")
                    ),
                ));
            }
            Ok(())
        }
        "add" | "append" | "edit" => {
            let oid = target
                .or_else(|| repo.resolve_ref("HEAD").ok())
                .ok_or_else(|| Error::fatal("cannot resolve HEAD"))?;
            let old = read_note(&repo, &note_ref, oid)?;
            if subcommand == "add" && old.is_some() && !parsed.is_set("force") {
                return Err(Error::fatal(format!("already has a note for object {oid}")));
            }
            if subcommand == "edit" && old.is_none() && !parsed.is_set("allow-empty") {
                return Err(Error::fatal(format!("no note found for object {oid}")));
            }
            let mut message = message_from_args(&parsed)?;
            if let Some(reuse) = parsed
                .value("reuse-message")
                .or_else(|| parsed.value("reedit-message"))
            {
                let from = ori_core::revision::resolve(&repo, &reuse.to_string_lossy())?;
                message = read_note(&repo, &note_ref, from)?
                    .ok_or_else(|| Error::fatal("no note found for object"))?;
            } else if message.is_empty() && subcommand == "edit" {
                message = old.clone().unwrap_or_default();
            }
            if subcommand == "append"
                && let Some(old) = old
            {
                let mut combined = old;
                if !combined.is_empty() && !combined.ends_with(b"\n") {
                    combined.push(b'\n');
                }
                combined.extend_from_slice(&message);
                message = combined;
            }
            if message.is_empty() && !parsed.is_set("allow-empty") {
                return Err(Error::fatal("empty note message"));
            }
            if !parsed.is_set("dry-run") {
                write_note(&repo, &note_ref, oid, &message, &subcommand)?;
            }
            Ok(())
        }
        "remove" => {
            let oid = target
                .or_else(|| repo.resolve_ref("HEAD").ok())
                .ok_or_else(|| Error::fatal("cannot resolve HEAD"))?;
            let mut notes = note_map(&repo, &note_ref)?;
            if notes.remove(&oid).is_none() && !parsed.is_set("ignore-missing") {
                return Err(Error::fatal(format!("no note found for object {oid}")));
            }
            write_notes(&repo, &note_ref, notes, "remove")?;
            if !parsed.is_set("ignore-missing") {
                let name = operands.first().map(String::as_str).unwrap_or("HEAD");
                return Err(Error::Exit(0, format!("Removing note for object {name}")));
            }
            Ok(())
        }
        "copy" => {
            if operands.len() < 2 {
                return Err(Error::Usage(format!(
                    "error: copy requires two object arguments\n{USAGE}"
                )));
            }
            let from = ori_core::revision::resolve(&repo, &operands[0])?;
            let to = ori_core::revision::resolve(&repo, &operands[1])?;
            let note = read_note(&repo, &note_ref, from)?
                .ok_or_else(|| Error::fatal("no note found for object"))?;
            let mut notes = note_map(&repo, &note_ref)?;
            if notes.contains_key(&to) && !parsed.is_set("force") {
                return Err(Error::fatal("target already has a note"));
            }
            notes.insert(to, note);
            write_notes(&repo, &note_ref, notes, "copy")
        }
        "prune" => {
            if parsed.is_set("dry-run") {
                Ok(())
            } else {
                write_notes(&repo, &note_ref, note_map(&repo, &note_ref)?, "prune")
            }
        }
        "merge" => Err(Error::fatal("notes merge requires a notes merge strategy")),
        _ => Err(Error::Usage(format!(
            "error: unknown subcommand: `{subcommand}'\n{USAGE}"
        ))),
    }
}

fn message_from_args(parsed: &ParsedArgs) -> Result<Vec<u8>> {
    let mut message = Vec::new();
    for (i, value) in parsed.values("message").iter().enumerate() {
        if i > 0 {
            message.extend_from_slice(b"\n\n");
        }
        message.extend_from_slice(ori_core::worktree::os_bytes(value));
    }
    if !message.is_empty() && !message.ends_with(b"\n") {
        message.push(b'\n');
    }
    if let Some(file) = parsed.value("file") {
        if file == OsStr::new("-") {
            io::stdin().read_to_end(&mut message)?;
        } else {
            message = fs::read(Path::new(file))?;
        }
    }
    Ok(message)
}
fn note_entries(repo: &Repository, note_ref: &str) -> Result<Vec<(Option<ObjectId>, ObjectId)>> {
    let mut out = Vec::new();
    for entry in repo.read_tree_entries(note_ref).unwrap_or_default() {
        let note = entry.oid;
        let key = entry
            .path
            .iter()
            .filter(|b| **b != b'/')
            .copied()
            .collect::<Vec<_>>();
        let target = std::str::from_utf8(&key)
            .ok()
            .and_then(|s| ObjectId::from_hex(repo.hash, s).ok());
        out.push((target, note));
    }
    Ok(out)
}
fn note_map(repo: &Repository, note_ref: &str) -> Result<BTreeMap<ObjectId, Vec<u8>>> {
    let mut map = BTreeMap::new();
    for entry in repo.read_tree_entries(note_ref).unwrap_or_default() {
        let key = entry
            .path
            .iter()
            .filter(|b| **b != b'/')
            .copied()
            .collect::<Vec<_>>();
        if let Ok(s) = std::str::from_utf8(&key)
            && let Ok(target) = ObjectId::from_hex(repo.hash, s)
        {
            map.insert(target, repo.read_object(&entry.oid)?.data);
        }
    }
    Ok(map)
}
fn read_note(repo: &Repository, note_ref: &str, target: ObjectId) -> Result<Option<Vec<u8>>> {
    Ok(note_map(repo, note_ref)?.remove(&target))
}
fn write_note(
    repo: &Repository,
    note_ref: &str,
    target: ObjectId,
    message: &[u8],
    command: &str,
) -> Result<()> {
    let mut notes = note_map(repo, note_ref)?;
    notes.insert(target, message.to_vec());
    write_notes(repo, note_ref, notes, command)
}
fn write_notes(
    repo: &Repository,
    note_ref: &str,
    notes: BTreeMap<ObjectId, Vec<u8>>,
    command: &str,
) -> Result<()> {
    let parent = repo.resolve_ref(note_ref).ok();
    let mut index = Index::new(2, repo.hash)?;
    for (target, data) in notes {
        let blob = repo.write_object(&GitObject {
            kind: ObjectKind::Blob,
            data,
        })?;
        let hex = target.to_hex();
        index.entries.push(IndexEntry {
            ctime_seconds: 0,
            ctime_nanoseconds: 0,
            mtime_seconds: 0,
            mtime_nanoseconds: 0,
            dev: 0,
            ino: 0,
            mode: 0o100644,
            uid: 0,
            gid: 0,
            size: 0,
            oid: blob,
            flags: EntryFlags::default(),
            path: hex.into_bytes(),
        });
    }
    let tree = repo.write_tree_from_index(&index, false)?;
    let config = Config::read_all(Some(repo))?;
    let environment = |n: &str| std::env::var(n).ok();
    let configuration = |k: &str| config.value(k).map(str::to_owned);
    let author = build_identity(IdentityRole::Author, environment, configuration, || None)?;
    let committer = build_identity(IdentityRole::Committer, environment, configuration, || None)?;
    let action = match command {
        "remove" => "removed",
        "copy" => "added",
        "prune" => "pruned",
        _ => "added",
    };
    let message = format!("Notes {action} by 'git notes {command}'\n").into_bytes();
    let commit = Commit {
        tree,
        parents: parent.into_iter().collect(),
        author,
        committer,
        extra_headers: Vec::new(),
        message,
    };
    let oid = repo.write_object(&commit.into_object(repo.hash)?)?;
    let change = ori_core::refs::RefChange::update(note_ref, ori_core::refs::RefValue::Oid(oid));
    repo.apply_ref_transaction(&[change], Some("notes: update"))
}

pub fn display_note(repo: &Repository, oid: ObjectId, reference: Option<&str>) -> Result<Vec<u8>> {
    let config = Config::read_all(Some(repo))?;
    let note_ref = reference
        .or_else(|| config.value("notes.displayRef"))
        .or_else(|| config.value("notes.ref"))
        .unwrap_or("refs/notes/commits");
    Ok(read_note(repo, note_ref, oid)?.unwrap_or_default())
}
