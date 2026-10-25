use std::env;
use std::ffi::OsString;
use std::fs;

use ori_core::config::{Config, write_lockfile};
use ori_core::ident::{IdentityRole, build_identity};
use ori_core::object::ObjectKind;
use ori_core::object::typed::Commit;
use ori_core::repo::Repository;
use ori_core::worktree::require_worktree;
use ori_core::{Error, ObjectId, Result};

use super::ref_commands;
use super::worktree;

pub fn run(args: &[OsString]) -> Result<()> {
    let mut all = false;
    let mut quiet = false;
    let mut messages = Vec::new();
    let mut index = 0;
    let mut options = true;
    while index < args.len() {
        let arg = args[index].to_string_lossy();
        if options && arg == "--" {
            options = false;
        } else if options && (arg == "-a" || arg == "--all") {
            all = true;
        } else if options && (arg == "-q" || arg == "--quiet") {
            quiet = true;
        } else if options && (arg == "-m" || arg == "--message") {
            index += 1;
            messages.push(
                args.get(index)
                    .ok_or_else(|| Error::Usage("error: -m requires a message".into()))?
                    .to_string_lossy()
                    .into_owned(),
            );
        } else if options && let Some(message) = arg.strip_prefix("--message=") {
            messages.push(message.to_owned());
        } else if options && arg.starts_with('-') && arg.len() > 2 {
            let flags = &arg[1..];
            let mut offset = 0;
            while offset < flags.len() {
                let flag = flags.as_bytes()[offset] as char;
                match flag {
                    'a' => all = true,
                    'q' => quiet = true,
                    'm' => {
                        let message = if offset + 1 < flags.len() {
                            flags[offset + 1..].to_owned()
                        } else {
                            index += 1;
                            args.get(index)
                                .ok_or_else(|| Error::Usage("error: -m requires a message".into()))?
                                .to_string_lossy()
                                .into_owned()
                        };
                        messages.push(message);
                        break;
                    }
                    _ => return Err(Error::Usage(format!("error: unknown option -{flag}"))),
                }
                offset += 1;
            }
        } else if options && arg.starts_with('-') {
            return Err(Error::Usage(format!("error: unknown option {arg}")));
        } else {
            return Err(Error::Usage(format!(
                "error: pathspec '{}' did not match",
                arg
            )));
        }
        index += 1;
    }
    if messages.is_empty() {
        return Err(Error::fatal("commit message is required"));
    }

    let repo = Repository::discover()?;
    require_worktree(&repo)?;
    if all {
        worktree::add(&[OsString::from("--update")])?;
    }
    let index = repo.read_index()?;
    let tree = repo.write_tree_from_index(&index, false)?;
    let config = Config::read_all(Some(&repo))?;
    let environment = |name: &str| env::var(name).ok();
    let configuration = |key: &str| config.value(key).map(str::to_owned);
    let author = build_identity(IdentityRole::Author, environment, configuration, || None)?;
    let committer = build_identity(IdentityRole::Committer, environment, configuration, || None)?;
    let parent = repo.resolve_ref("HEAD").ok().filter(|oid| !oid.is_null());
    if let Some(parent) = parent
        && repo.read_object(&parent)?.kind != ObjectKind::Commit
    {
        return Err(Error::fatal("HEAD does not point to a commit"));
    }
    let mut message = messages.join("\n\n").into_bytes();
    while message.last() == Some(&b'\n') {
        message.pop();
    }
    message.push(b'\n');
    let display_message = String::from_utf8_lossy(&message).trim_end().to_owned();
    let object = Commit {
        tree,
        parents: parent.into_iter().collect(),
        author,
        committer,
        extra_headers: Vec::new(),
        message,
    }
    .into_object(repo.hash)?;
    let oid = repo.write_object(&object)?;
    let head = fs::read_to_string(repo.git_dir.join("HEAD"))?;
    if let Some(reference) = head.trim().strip_prefix("ref: ") {
        let mut update = vec![OsString::from(reference), OsString::from(oid.to_hex())];
        update.push(OsString::from(
            parent
                .map(|value| value.to_hex())
                .unwrap_or_else(|| ObjectId::null(repo.hash).to_hex()),
        ));
        ref_commands::update_ref(&update)?;
    } else {
        write_lockfile(&repo.git_dir.join("HEAD"), format!("{oid}\n").as_bytes())?;
    }
    if !quiet {
        println!("[{}] {}", oid.to_hex(), display_message);
    }
    Ok(())
}
