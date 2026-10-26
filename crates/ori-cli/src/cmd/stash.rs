use std::collections::BTreeMap;
use std::fs;

use ori_core::commit::head_branch;
use ori_core::config::{Config, write_lockfile};
use ori_core::ident::{Identity, IdentityRole, build_identity};
use ori_core::index::{EntryFlags, IndexEntry};
use ori_core::merge::{self, MergeOptions};
use ori_core::object::typed::Commit;
use ori_core::object::{GitObject, ObjectKind};
use ori_core::refs::{ExpectedValue, RefChange, RefValue};
use ori_core::repo::Repository;
use ori_core::worktree::{apply_stat, read_worktree_file, worktree_path};
use ori_core::{Error, ObjectId, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git stash list [<log-options>]\n   or: git stash show [-u | --include-untracked | --only-untracked] [<diff-options>] [<stash>]\n   or: git stash drop [-q | --quiet] [<stash>]\n   or: git stash pop [--index] [-q | --quiet] [<stash>]\n   or: git stash apply [--index] [-q | --quiet] [--label-ours=<label>] [--label-theirs=<label>] [--label-base=<label>] [<stash>]\n   or: git stash branch <branchname> [<stash>]\n   or: git stash [push] [-p | --patch] [-S | --staged] [-k | --[no-]keep-index] [-q | --quiet]\n                 [-u | --include-untracked] [-a | --all] [(-m | --message) <message>]\n                 [--pathspec-from-file=<file> [--pathspec-file-nul]]\n                 [--] [<pathspec>...]\n   or: git stash save [-p | --patch] [-S | --staged] [-k | --[no-]keep-index] [-q | --quiet]\n                 [-u | --include-untracked] [-a | --all] [<message>]\n   or: git stash clear\n   or: git stash create [<message>]\n   or: git stash store [(-m | --message) <message>] [-q | --quiet] <commit>\n   or: git stash export (--print | --to-ref <ref>) [<stash>...]\n   or: git stash import <commit>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(Some('q'), "quiet", false, "be quiet"),
    Opt::boolean(Some('k'), "keep-index", true, "keep the index changes"),
    Opt::boolean(
        Some('u'),
        "include-untracked",
        false,
        "include untracked files",
    ),
    Opt::boolean(
        Some('a'),
        "all",
        false,
        "include untracked and ignored files",
    ),
    Opt::boolean(Some('S'), "staged", false, "stash only the staged changes"),
    Opt::boolean(None, "index", false, "try to reinstate the index"),
    Opt::string_list(
        Some('m'),
        "message",
        "message",
        false,
        "stash with this message",
    ),
    Opt::string(None, "format", "format", false, "format the stash list"),
    Opt::boolean(Some('p'), "patch", false, "interactively select hunks"),
    Opt::boolean(None, "stat", true, "show the diffstat"),
    Opt::boolean(
        None,
        "only-untracked",
        false,
        "only show untracked files in the diff",
    ),
    Opt::string(
        None,
        "label-ours",
        "label",
        false,
        "label for the current branch",
    ),
    Opt::string(None, "label-theirs", "label", false, "label for the stash"),
    Opt::string(
        None,
        "label-base",
        "label",
        false,
        "label for the common base",
    ),
    Opt::string(
        None,
        "pathspec-from-file",
        "file",
        false,
        "read pathspec from file",
    ),
    Opt::boolean(
        None,
        "pathspec-file-nul",
        false,
        "with --pathspec-from-file, pathspec elements are NUL-separated",
    ),
    Opt::boolean(None, "print", false, "print the exported ref"),
    Opt::string(None, "to-ref", "ref", false, "export to the specified ref"),
    Opt::optional(
        None,
        "pretty",
        "format",
        false,
        "pretty-print the stash list",
    ),
    Opt::string(
        None,
        "date",
        "format",
        false,
        "show dates in the specified format",
    ),
    Opt::string_list(
        None,
        "grep",
        "pattern",
        false,
        "limit stashes to matching messages",
    ),
    Opt::boolean(None, "all-match", false, "match all --grep patterns"),
    Opt::boolean(
        None,
        "first-parent",
        false,
        "follow only the first parent commit",
    ),
    Opt::boolean(Some('z'), "null", false, "terminate entries with NUL"),
];

pub fn run(args: ParsedArgs) -> Result<()> {
    if args.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let repo = Repository::discover()?;
    let command = args
        .arguments
        .first()
        .and_then(|s| s.to_str())
        .unwrap_or("push");
    let tail = &args.arguments[usize::from(
        args.arguments
            .first()
            .and_then(|s| s.to_str())
            .is_some_and(is_subcommand),
    )..];
    match command {
        "push" | "save" => push(&repo, &args, tail),
        "list" => list(&repo, &args),
        "show" => show(&repo, tail.first()),
        "apply" => apply(&repo, tail.first(), false),
        "pop" => apply(&repo, tail.first(), true),
        "drop" => drop_stash(&repo, tail.first()),
        "clear" => clear(&repo),
        "create" => create(&repo),
        "store" => store(&repo, tail.first()),
        "branch" => branch(&repo, tail),
        _ => Err(Error::Usage(format!("{USAGE}\n"))),
    }
}

fn is_subcommand(value: &str) -> bool {
    matches!(
        value,
        "push"
            | "save"
            | "list"
            | "show"
            | "apply"
            | "pop"
            | "drop"
            | "clear"
            | "create"
            | "store"
            | "branch"
    )
}

fn push(repo: &Repository, args: &ParsedArgs, _paths: &[std::ffi::OsString]) -> Result<()> {
    let head = repo.resolve_ref("HEAD")?;
    let snapshot = repo.status_snapshot("all", args.is_set("all"))?;
    let changed = snapshot
        .items
        .iter()
        .any(|item| item.index_status != ' ' || item.worktree_status != ' ' || item.untracked);
    if !changed {
        println!("No local changes to save");
        return Ok(());
    }
    let (stash_oid, index_oid) = create_stash(repo, args, true)?;
    let _ = index_oid;
    let reset_target = if args.is_set("keep-index") {
        let stash = read_commit(repo, stash_oid)?;
        *stash.parents.get(1).unwrap_or(&head)
    } else {
        head
    };
    let reset_args = [
        std::ffi::OsString::from("--hard"),
        std::ffi::OsString::from("--quiet"),
        std::ffi::OsString::from(reset_target.to_hex()),
    ];
    super::dispatch("reset", &reset_args)?;
    let mut clean_index = repo.read_index()?;
    clean_index.entries = repo.read_tree_entries(&reset_target.to_hex())?;
    repo.write_index(&clean_index)?;
    if !args.is_set("quiet") {
        let branch = head_branch(repo).unwrap_or_else(|| "HEAD".to_owned());
        let message = args
            .value("message")
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "WIP".to_owned());
        println!("Saved working directory and index state On {branch}: {message}");
    }
    Ok(())
}

pub(super) fn create_stash(
    repo: &Repository,
    args: &ParsedArgs,
    store: bool,
) -> Result<(ObjectId, ObjectId)> {
    let head = repo.resolve_ref("HEAD")?;
    let branch = head_branch(repo).unwrap_or_else(|| "HEAD".to_owned());
    let head_commit = read_commit(repo, head)?;
    let head_subject = subject(&head_commit.message);
    let config = Config::read_all(Some(repo))?;
    let author = identity(&config, IdentityRole::Author)?;
    let committer = identity(&config, IdentityRole::Committer)?;
    let mut index = repo.read_index()?;
    let index_tree = repo.write_tree_from_index(&index, false)?;
    let index_message = format!("index on {branch}: {} {head_subject}\n", short(head));
    let index_commit = repo.write_object(
        &Commit {
            tree: index_tree,
            parents: vec![head],
            author: author.clone(),
            committer: committer.clone(),
            extra_headers: Vec::new(),
            message: index_message.into_bytes(),
        }
        .into_object(repo.hash)?,
    )?;
    let root = repo
        .worktree
        .as_deref()
        .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?;
    let mut entries = index
        .entries
        .iter()
        .filter(|entry| entry.stage() == 0)
        .map(|entry| (entry.path.clone(), entry.clone()))
        .collect::<BTreeMap<_, _>>();
    let snapshot = repo.status_snapshot(
        if args.is_set("include-untracked") || args.is_set("all") {
            "all"
        } else {
            "no"
        },
        args.is_set("all"),
    )?;
    for item in snapshot.items {
        let path = item.path;
        if item.untracked && !args.is_set("include-untracked") && !args.is_set("all") {
            continue;
        }
        let full = worktree_path(root, &path);
        match read_worktree_file(&full, true, true) {
            Ok((data, mode, metadata)) => {
                let oid = repo.write_object(&GitObject {
                    kind: ObjectKind::Blob,
                    data: data.clone(),
                })?;
                let mut entry = IndexEntry {
                    ctime_seconds: 0,
                    ctime_nanoseconds: 0,
                    mtime_seconds: 0,
                    mtime_nanoseconds: 0,
                    dev: 0,
                    ino: 0,
                    mode,
                    uid: 0,
                    gid: 0,
                    size: 0,
                    oid,
                    flags: EntryFlags::default(),
                    path: path.clone(),
                };
                apply_stat(&mut entry, &metadata);
                entries.insert(path, entry);
            }
            Err(_) => {
                entries.remove(&path);
            }
        }
    }
    index.entries = entries.into_values().collect();
    let worktree_tree = repo.write_tree_from_index(&index, false)?;
    let custom = args
        .value("message")
        .map(|v| v.to_string_lossy().into_owned());
    let message = custom.as_ref().map_or_else(
        || format!("WIP on {branch}: {} {head_subject}\n", short(head)),
        |custom| format!("On {branch}: {custom}"),
    );
    let stash = repo.write_object(
        &Commit {
            tree: worktree_tree,
            parents: vec![head, index_commit],
            author,
            committer,
            extra_headers: Vec::new(),
            message: message.into_bytes(),
        }
        .into_object(repo.hash)?,
    )?;
    if store {
        let change = RefChange {
            name: "refs/stash".to_owned(),
            new_value: Some(RefValue::Oid(stash)),
            expected: ExpectedValue::Any,
            verify_only: false,
            no_deref: true,
            create_reflog: true,
        };
        let reflog_message = custom.as_ref().map_or_else(
            || format!("WIP on {branch}: {} {head_subject}", short(head)),
            |custom| format!("On {branch}: {custom}"),
        );
        repo.apply_ref_transaction(&[change], Some(&reflog_message))?;
    }
    Ok((stash, index_commit))
}

fn list(repo: &Repository, _args: &ParsedArgs) -> Result<()> {
    let entries = reflog(repo)?;
    let subjects = reflog_subjects(repo);
    for (index, oid) in entries.iter().enumerate() {
        let label = subjects.get(index).cloned().unwrap_or_else(|| {
            subject(
                &read_commit(repo, *oid)
                    .map(|commit| commit.message)
                    .unwrap_or_default(),
            )
        });
        println!("stash@{{{index}}}: {label}");
    }
    Ok(())
}

fn show(repo: &Repository, spec: Option<&std::ffi::OsString>) -> Result<()> {
    let stash = resolve_stash(repo, spec)?;
    let commit = read_commit(repo, stash)?;
    let base = *commit
        .parents
        .first()
        .ok_or_else(|| Error::fatal("invalid stash commit"))?;
    let before = ori_core::tree_diff::tree_snapshot(
        repo,
        &ori_core::revision::read_commit(repo, base)?.tree.to_hex(),
    )?;
    let after = ori_core::tree_diff::tree_snapshot(repo, &commit.tree.to_hex())?;
    let changes = ori_core::tree_diff::compare(&before, &after);
    for change in changes {
        let path = change
            .new
            .as_ref()
            .or(change.old.as_ref())
            .map(|entry| &entry.path)
            .unwrap();
        println!(
            "diff --git a/{} b/{}",
            String::from_utf8_lossy(path),
            String::from_utf8_lossy(path)
        );
    }
    Ok(())
}

pub(super) fn apply_autostash(repo: &Repository, stash_oid: ObjectId) -> Result<bool> {
    let stash = read_commit(repo, stash_oid)?;
    let base = *stash
        .parents
        .first()
        .ok_or_else(|| Error::fatal("invalid stash commit"))?;
    let head = repo.resolve_ref("HEAD")?;
    let base_tree = ori_core::revision::read_commit(repo, base)?.tree;
    let head_tree = ori_core::revision::read_commit(repo, head)?.tree;
    let previous_index = repo.read_index()?;
    let result = merge::merge_tree_ids(
        repo,
        base_tree,
        head_tree,
        stash.tree,
        &MergeOptions::default(),
    )?;
    merge::apply_worktree_updates(repo, &result)?;
    if result.is_clean() {
        repo.write_index(&previous_index)?;
    }
    Ok(result.is_clean())
}

fn apply(repo: &Repository, spec: Option<&std::ffi::OsString>, pop: bool) -> Result<()> {
    let stash_oid = resolve_stash(repo, spec)?;
    let stash = read_commit(repo, stash_oid)?;
    let base = *stash
        .parents
        .first()
        .ok_or_else(|| Error::fatal("invalid stash commit"))?;
    let head = repo.resolve_ref("HEAD")?;
    let base_tree = ori_core::revision::read_commit(repo, base)?.tree;
    let head_tree = ori_core::revision::read_commit(repo, head)?.tree;
    let previous_index = repo.read_index()?;
    let result = merge::merge_tree_ids(
        repo,
        base_tree,
        head_tree,
        stash.tree,
        &MergeOptions::default(),
    )?;
    merge::apply_worktree_updates(repo, &result)?;
    write_lockfile(
        &repo.git_dir.join("AUTO_MERGE"),
        format!("{}\n", result.tree).as_bytes(),
    )?;
    if result.is_clean() {
        repo.write_index(&previous_index)?;
    }
    if !result.is_clean() {
        return Err(Error::Exit(1, String::new()));
    }
    if pop {
        drop_stash(repo, spec)?;
    }
    show_applied_status(repo)
}

fn drop_stash(repo: &Repository, spec: Option<&std::ffi::OsString>) -> Result<()> {
    let index = stash_index(spec)?;
    let mut entries = reflog(repo)?;
    if index >= entries.len() {
        return Err(Error::fatal("log for refs/stash is empty"));
    }
    entries.remove(index);
    let ref_path = repo.common_dir.join("refs/stash");
    let log_path = repo.common_dir.join("logs/refs/stash");
    if let Some(oid) = entries.first() {
        write_lockfile(&ref_path, format!("{oid}\n").as_bytes())?;
    } else {
        fs::remove_file(&ref_path).ok();
    }

    let log = fs::read(&log_path).unwrap_or_default();
    let mut lines = log
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .map(<[u8]>::to_vec)
        .collect::<Vec<_>>();
    let line_index = lines.len().saturating_sub(index + 1);
    if line_index < lines.len() {
        let removed_old = reflog_old_value(&lines[line_index]);
        lines.remove(line_index);
        if let (Some(old), Some(next)) = (removed_old, lines.get_mut(line_index)) {
            *next = rewrite_reflog_old_value(next, &old);
        }
    }
    let mut out = Vec::new();
    for line in lines {
        out.extend_from_slice(&line);
        out.push(b'\n');
    }
    if !out.is_empty() {
        write_lockfile(&log_path, &out)?;
    } else {
        fs::remove_file(log_path).ok();
    }
    Ok(())
}

fn clear(repo: &Repository) -> Result<()> {
    fs::remove_file(repo.common_dir.join("refs/stash")).ok();
    fs::remove_file(repo.common_dir.join("logs/refs/stash")).ok();
    Ok(())
}

fn create(repo: &Repository) -> Result<()> {
    let (oid, _) = create_stash(repo, &ParsedArgs::default(), false)?;
    println!("{oid}");
    Ok(())
}

fn store(repo: &Repository, oid: Option<&std::ffi::OsString>) -> Result<()> {
    let oid = oid
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error::Usage(format!("{USAGE}\n")))?;
    let oid = ori_core::revision::resolve(repo, &format!("{oid}^{{commit}}"))?;
    if read_commit(repo, oid)?.parents.len() < 2 {
        return Err(Error::fatal(format!("{oid} is not a stash commit")));
    }
    repo.apply_ref_transaction(
        &[RefChange {
            name: "refs/stash".to_owned(),
            new_value: Some(RefValue::Oid(oid)),
            expected: ExpectedValue::Any,
            verify_only: false,
            no_deref: true,
            create_reflog: true,
        }],
        Some("stash: store"),
    )
}

fn branch(repo: &Repository, args: &[std::ffi::OsString]) -> Result<()> {
    let name = args
        .first()
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error::Usage(format!("{USAGE}\n")))?;
    let stash = resolve_stash(repo, args.get(1))?;
    let commit = read_commit(repo, stash)?;
    let base = *commit
        .parents
        .first()
        .ok_or_else(|| Error::fatal("invalid stash commit"))?;
    repo.create_branch_ref(name, base, false)?;
    repo.set_symbolic_head(&format!("refs/heads/{name}"))?;
    apply(repo, args.get(1), false)
}

fn resolve_stash(repo: &Repository, spec: Option<&std::ffi::OsString>) -> Result<ObjectId> {
    if let Some(value) = spec.and_then(|s| s.to_str()) {
        if let Some(number) = value
            .strip_prefix("stash@{")
            .and_then(|v| v.strip_suffix('}'))
        {
            let n = number
                .parse::<usize>()
                .map_err(|_| Error::fatal("invalid stash reference"))?;
            return reflog(repo)?
                .get(n)
                .copied()
                .ok_or_else(|| Error::fatal("stash@{0} is not a valid reference"));
        }
        return ori_core::revision::resolve(repo, value);
    }
    reflog(repo)?
        .first()
        .copied()
        .ok_or_else(|| Error::fatal("No stash entries found."))
}

fn stash_index(spec: Option<&std::ffi::OsString>) -> Result<usize> {
    let Some(value) = spec.and_then(|s| s.to_str()) else {
        return Ok(0);
    };
    value
        .strip_prefix("stash@{")
        .and_then(|v| v.strip_suffix('}'))
        .unwrap_or(value)
        .parse()
        .map_err(|_| Error::fatal("invalid stash reference"))
}

fn show_applied_status(repo: &Repository) -> Result<()> {
    let snapshot = repo.status_snapshot("normal", false)?;
    let branch = snapshot.branch.as_deref().unwrap_or("HEAD");
    println!("On branch {branch}");
    let staged = snapshot
        .items
        .iter()
        .filter(|item| item.index_status != ' ')
        .collect::<Vec<_>>();
    let unstaged = snapshot
        .items
        .iter()
        .filter(|item| item.worktree_status != ' ' && !item.untracked)
        .collect::<Vec<_>>();
    let untracked = snapshot
        .items
        .iter()
        .filter(|item| item.untracked)
        .collect::<Vec<_>>();
    if !staged.is_empty() {
        println!(
            "Changes to be committed:\n  (use \"git restore --staged <file>...\" to unstage)\n"
        );
        for item in &staged {
            println!(
                "\t{}:   {}",
                status_word(item.index_status),
                String::from_utf8_lossy(&item.path)
            );
        }
        println!();
    }
    if !unstaged.is_empty() {
        println!(
            "Changes not staged for commit:\n  (use \"git add <file>...\" to update what will be committed)\n  (use \"git restore <file>...\" to discard changes in working directory)"
        );
        for item in &unstaged {
            println!(
                "\t{}:   {}",
                status_word(item.worktree_status),
                String::from_utf8_lossy(&item.path)
            );
        }
        println!();
    }
    if !untracked.is_empty() {
        println!(
            "Untracked files:\n  (use \"git add <file>...\" to include in what will be committed)"
        );
        for item in &untracked {
            println!("\t{}", String::from_utf8_lossy(&item.path));
        }
        println!();
    }
    if staged.is_empty() && unstaged.is_empty() && untracked.is_empty() {
        println!("nothing to commit, working tree clean");
    } else if staged.is_empty() {
        println!("no changes added to commit (use \"git add\" and/or \"git commit -a\")");
    }
    Ok(())
}

fn status_word(status: char) -> &'static str {
    match status {
        'A' => "new file",
        'D' => "deleted",
        'R' => "renamed",
        'C' => "copied",
        'T' => "type changed",
        _ => "modified",
    }
}

fn reflog_subjects(repo: &Repository) -> Vec<String> {
    let bytes = fs::read(repo.common_dir.join("logs/refs/stash")).unwrap_or_default();
    bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let tab = line.iter().position(|byte| *byte == b'\t')?;
            Some(String::from_utf8_lossy(&line[tab + 1..]).into_owned())
        })
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

fn reflog_old_value(line: &[u8]) -> Option<Vec<u8>> {
    let separator = line.iter().position(|byte| *byte == b' ')?;
    Some(line[..separator].to_vec())
}

fn rewrite_reflog_old_value(line: &[u8], old: &[u8]) -> Vec<u8> {
    let Some(separator) = line.iter().position(|byte| *byte == b' ') else {
        return line.to_vec();
    };
    let mut rewritten = old.to_vec();
    rewritten.extend_from_slice(&line[separator..]);
    rewritten
}

fn reflog(repo: &Repository) -> Result<Vec<ObjectId>> {
    let bytes = fs::read(repo.common_dir.join("logs/refs/stash")).unwrap_or_default();
    let mut ids = bytes
        .split(|b| *b == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|b| *b == b' ');
            let _old = fields.next()?;
            let new = fields.next()?;
            let hex = std::str::from_utf8(new).ok()?;
            ObjectId::from_hex(repo.hash, hex).ok()
        })
        .collect::<Vec<_>>();
    ids.reverse();
    Ok(ids)
}

fn read_commit(repo: &Repository, oid: ObjectId) -> Result<Commit> {
    let object = repo.read_object(&oid)?;
    if object.kind != ObjectKind::Commit {
        return Err(Error::fatal("not a commit"));
    }
    Commit::parse(&object.data, repo.hash)
}
fn identity(config: &Config, role: IdentityRole) -> Result<Identity> {
    build_identity(
        role,
        |key| std::env::var(key).ok(),
        |key| config.value(key).map(str::to_owned),
        || std::env::var("HOSTNAME").ok(),
    )
}
fn subject(message: &[u8]) -> String {
    String::from_utf8_lossy(message.split(|b| *b == b'\n').next().unwrap_or_default())
        .trim()
        .to_owned()
}
fn short(oid: ObjectId) -> String {
    oid.to_hex()[..7].to_owned()
}
