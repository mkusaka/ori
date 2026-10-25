use std::collections::BTreeMap;
use std::fs;

use ori_core::commit::head_branch;
use ori_core::config::{Config, write_lockfile};
use ori_core::ident::{Identity, IdentityRole, build_identity};
use ori_core::index::Index;
use ori_core::merge::{MergeOptions, MergeResult, WorktreeUpdate};
use ori_core::object::ObjectKind;
use ori_core::object::typed::Commit;
use ori_core::repo::Repository;
use ori_core::sequencer::{SequencerState, StateLayout, TodoAction, TodoItem, TodoList};
use ori_core::{Error, ObjectId, Result};

use super::options::ParsedArgs;

const USAGE_PICK: &str = super::cherry_pick::USAGE;
const USAGE_REVERT: &str = super::revert::USAGE;

pub fn run_pick(args: ParsedArgs) -> Result<()> {
    run(args, false)
}
pub fn run_revert(args: ParsedArgs) -> Result<()> {
    run(args, true)
}

fn result_for_tree(repo: &Repository, tree: ObjectId) -> Result<MergeResult> {
    let entries = repo.read_tree_entries(&tree.to_hex())?;
    let mut index = Index::new(2, repo.hash)?;
    let mut worktree_updates = Vec::with_capacity(entries.len());
    for entry in entries {
        let object = repo.read_object(&entry.oid)?;
        if object.kind != ObjectKind::Blob {
            return Err(Error::fatal("tree entry does not refer to a blob"));
        }
        index.insert(entry.clone())?;
        worktree_updates.push(WorktreeUpdate {
            path: entry.path.clone(),
            entry: Some(entry),
            data: Some(object.data),
        });
    }
    Ok(MergeResult {
        tree,
        index,
        conflicted_index_stages: Vec::new(),
        conflicts: Vec::new(),
        messages: Vec::new(),
        rename_limit_exceeded: None,
        worktree_updates,
        merged_entries: BTreeMap::new(),
    })
}

fn no_commit_requested(args: &ParsedArgs) -> bool {
    args.options
        .iter()
        .filter_map(|option| match option.name.as_str() {
            "no-commit" => Some(true),
            "commit" => Some(false),
            _ => None,
        })
        .next_back()
        .unwrap_or(false)
}

fn run(args: ParsedArgs, revert: bool) -> Result<()> {
    let usage = if revert { USAGE_REVERT } else { USAGE_PICK };
    if args.is_set("help") {
        return Err(Error::UsageHelp(format!("{usage}\n")));
    }
    let repo = Repository::discover()?;
    let mode_count = ["continue", "skip", "abort", "quit"]
        .iter()
        .filter(|n| args.is_set(n))
        .count();
    if mode_count > 1 || (mode_count != 0 && !args.arguments.is_empty()) {
        return Err(Error::Usage(format!("{usage}\n")));
    }
    if args.is_set("continue") {
        return continue_current(&repo, &args, revert);
    }
    if args.is_set("abort") {
        return abort_sequence(&repo);
    }
    if args.is_set("quit") {
        return quit_sequence(&repo);
    }
    if args.is_set("skip") {
        restore_head(&repo)?;
        remove_current(&repo, revert)?;
    }
    if args.arguments.is_empty() {
        return Err(Error::Usage(format!("{usage}\n")));
    }
    if repo.git_dir.join("sequencer").exists() && !args.is_set("skip") {
        return Err(Error::fatal("cherry-pick is already in progress"));
    }
    let commits = expand_commits(&repo, &args.arguments)?;
    let no_commit = no_commit_requested(&args);
    let mainline = args
        .integer("mainline")
        .map(|n| usize::try_from(n).unwrap_or(0));
    if mainline == Some(0) {
        return Err(Error::fatal(
            "'mainline' expects a number greater than zero",
        ));
    }
    for (index, commit) in commits.iter().enumerate() {
        let source = ori_core::revision::read_commit(&repo, *commit)?;
        let head = match repo.resolve_ref("HEAD") {
            Ok(head) => head,
            Err(_error) if args.is_set("ff") && !revert && source.parents.is_empty() => {
                let result = result_for_tree(&repo, source.tree)?;
                ori_core::merge::apply_worktree_updates(&repo, &result)?;
                let config = Config::read_all(Some(&repo))?;
                let committer = identity(&config, IdentityRole::Committer)?;
                repo.update_head(*commit, &committer, "cherry-pick: fast-forward")?;
                continue;
            }
            Err(error) => return Err(error),
        };
        let ff_parent = mainline
            .and_then(|parent| parent.checked_sub(1))
            .unwrap_or(0);
        if args.is_set("ff")
            && !revert
            && (source.parents.len() == 1 || mainline.is_some())
            && source.parents.get(ff_parent) == Some(&head)
        {
            let result =
                ori_core::merge::merge_commits(&repo, head, *commit, &MergeOptions::default())?;
            ori_core::merge::apply_worktree_updates(&repo, &result)?;
            let config = Config::read_all(Some(&repo))?;
            let committer = identity(&config, IdentityRole::Committer)?;
            repo.update_head(*commit, &committer, "cherry-pick: fast-forward")?;
            continue;
        }
        let mut options = MergeOptions::default();
        for value in args.values("strategy-option") {
            options.apply_strategy_option(&value.to_string_lossy())?;
        }
        let result = if revert {
            ori_core::sequencer::apply_revert(&repo, head, *commit, mainline, &options)?
        } else {
            ori_core::sequencer::apply_pick(&repo, head, *commit, mainline, &options)?
        };
        ori_core::merge::apply_worktree_updates(&repo, &result)?;
        if !result.is_clean() {
            if revert || (!no_commit && std::env::var_os("GIT_CHERRY_PICK_HELP").is_none()) {
                let marker = if revert {
                    "REVERT_HEAD"
                } else {
                    "CHERRY_PICK_HEAD"
                };
                write_state(&repo, marker, format!("{commit}\n").as_bytes())?;
            }
            let remaining = commits[index + 1..]
                .iter()
                .map(|oid| TodoItem {
                    action: TodoAction::Pick,
                    commit: Some(*oid),
                    commit_text: None,
                    arguments: Vec::new(),
                    comment: None,
                })
                .collect();
            let mut todo = TodoList::default();
            todo.items = remaining;
            let state = SequencerState {
                todo,
                head: Some(head),
                original_head: Some(repo.resolve_ref("ORIG_HEAD").unwrap_or(head)),
                current: Some(*commit),
                message: Some(source.message.clone()),
                ..SequencerState::default()
            };
            state.write(&repo, StateLayout::Sequencer)?;
            write_state(
                &repo,
                "sequencer/operation",
                if revert {
                    b"revert\n"
                } else {
                    b"cherry-pick\n"
                },
            )?;
            if no_commit {
                write_state(&repo, "sequencer/no-commit", b"\n")?;
            }
            if !args.is_set("quiet") {
                for message in &result.messages {
                    println!("{}", String::from_utf8_lossy(&message.message));
                }
                eprintln!(
                    "error: could not {} {}... {}",
                    if revert { "revert" } else { "apply" },
                    short(*commit),
                    subject(&source.message)
                );
            }
            return Err(Error::Exit(1, String::new()));
        }
        if no_commit {
            if revert {
                write_state(&repo, "REVERT_HEAD", format!("{commit}\n").as_bytes())?;
            }
            let message = if revert {
                revert_message(&source.message, *commit)
            } else {
                source.message.clone()
            };
            write_state(&repo, "MERGE_MSG", &message)?;
            write_state(&repo, "AUTO_MERGE", format!("{}\n", result.tree).as_bytes())?;
            continue;
        }
        if result.tree == ori_core::revision::read_commit(&repo, head)?.tree {
            let empty_mode = args.value("empty").map(|value| value.to_string_lossy());
            let keep_empty = args.is_set("allow-empty")
                || args.is_set("keep-redundant-commits")
                || empty_mode.as_deref() == Some("keep");
            if empty_mode.as_deref() == Some("drop") {
                continue;
            }
            if !keep_empty {
                return Err(if revert {
                    Error::fatal("revert is empty")
                } else {
                    Error::Exit(1, "The previous cherry-pick is now empty\n".to_owned())
                });
            }
        }
        commit_pick(
            &repo,
            *commit,
            source,
            revert,
            args.is_set("x"),
            !args.is_set("quiet"),
        )?;
    }
    if args.is_set("skip") {
        run_todo(&repo, &args, revert)?;
    }
    Ok(())
}

fn continue_current(repo: &Repository, args: &ParsedArgs, revert: bool) -> Result<()> {
    let marker = if revert {
        "REVERT_HEAD"
    } else {
        "CHERRY_PICK_HEAD"
    };
    let current = fs::read_to_string(repo.git_dir.join(marker))
        .map_err(|_| Error::fatal("no cherry-pick or revert in progress"))?;
    let oid = ObjectId::from_hex(repo.hash, current.trim())?;
    let commit = ori_core::revision::read_commit(repo, oid)?;
    let index = repo.read_index()?;
    if index.entries.iter().any(|entry| entry.stage() != 0) {
        return Err(Error::fatal(
            "Committing is not possible because you have unmerged files.",
        ));
    }
    let no_commit = repo.git_dir.join("sequencer/no-commit").exists() || no_commit_requested(args);
    if !no_commit {
        commit_pick(
            repo,
            oid,
            commit,
            revert,
            args.is_set("x"),
            !args.is_set("quiet"),
        )?;
    }
    remove_current(repo, revert)?;
    run_todo(repo, args, revert)
}

fn run_todo(repo: &Repository, args: &ParsedArgs, revert: bool) -> Result<()> {
    let todo_path = repo.git_dir.join("sequencer/todo");
    let mut todo = TodoList::parse(&fs::read(&todo_path).unwrap_or_default(), repo.hash)?;
    todo.resolve_commits(repo)?;
    let commits = todo
        .items
        .iter()
        .filter_map(|item| item.commit)
        .collect::<Vec<_>>();
    fs::remove_dir_all(repo.git_dir.join("sequencer")).ok();
    for (index, oid) in commits.iter().enumerate() {
        let source = ori_core::revision::read_commit(repo, *oid)?;
        let head = repo.resolve_ref("HEAD")?;
        let options = MergeOptions::default();
        let result = if revert {
            ori_core::sequencer::apply_revert(
                repo,
                head,
                *oid,
                args.integer("mainline").map(|n| n as usize),
                &options,
            )?
        } else {
            ori_core::sequencer::apply_pick(
                repo,
                head,
                *oid,
                args.integer("mainline").map(|n| n as usize),
                &options,
            )?
        };
        ori_core::merge::apply_worktree_updates(repo, &result)?;
        if !result.is_clean() {
            let marker = if revert {
                "REVERT_HEAD"
            } else {
                "CHERRY_PICK_HEAD"
            };
            write_state(repo, marker, format!("{oid}\n").as_bytes())?;
            let remaining = commits[index + 1..]
                .iter()
                .map(|commit| TodoItem {
                    action: TodoAction::Pick,
                    commit: Some(*commit),
                    commit_text: None,
                    arguments: Vec::new(),
                    comment: None,
                })
                .collect();
            let mut todo = TodoList::default();
            todo.items = remaining;
            SequencerState {
                todo,
                head: Some(head),
                original_head: Some(head),
                current: Some(*oid),
                message: Some(source.message.clone()),
                ..SequencerState::default()
            }
            .write(repo, StateLayout::Sequencer)?;
            write_state(
                repo,
                "sequencer/operation",
                if revert {
                    b"revert\n"
                } else {
                    b"cherry-pick\n"
                },
            )?;
            return Err(Error::Exit(1, String::new()));
        }
        if !no_commit_requested(args) {
            commit_pick(
                repo,
                *oid,
                source,
                revert,
                args.is_set("x"),
                !args.is_set("quiet"),
            )?;
        }
    }
    fs::remove_dir_all(repo.git_dir.join("sequencer")).ok();
    Ok(())
}

fn commit_pick(
    repo: &Repository,
    original: ObjectId,
    source: Commit,
    revert: bool,
    append_source: bool,
    report: bool,
) -> Result<()> {
    let config = Config::read_all(Some(repo))?;
    let committer = identity(&config, IdentityRole::Committer)?;
    let head = repo.resolve_ref("HEAD")?;
    let index = repo.read_index()?;
    let mut message = if revert {
        revert_message(&source.message, original)
    } else {
        source.message.clone()
    };
    if append_source && !revert {
        while message.ends_with(b"\n") {
            message.pop();
        }
        message
            .extend_from_slice(format!("\n\n(cherry picked from commit {original})\n").as_bytes());
    }
    let (oid, _) = repo.commit_index(
        &index,
        vec![head],
        source.author,
        committer,
        Vec::new(),
        message.clone(),
        if revert { "revert" } else { "cherry-pick" },
    )?;
    if report {
        println!(
            "[{} {}] {}",
            head_branch(repo).as_deref().unwrap_or("detached HEAD"),
            short(oid),
            subject(&message)
        );
    }
    Ok(())
}

fn revert_message(message: &[u8], oid: ObjectId) -> Vec<u8> {
    let title = subject(message);
    format!("Revert \"{title}\"\n\nThis reverts commit {oid}.\n").into_bytes()
}

fn expand_commits(repo: &Repository, arguments: &[std::ffi::OsString]) -> Result<Vec<ObjectId>> {
    let mut result = Vec::new();
    for arg in arguments {
        let text = arg
            .to_str()
            .ok_or_else(|| Error::fatal("invalid object name"))?;
        if let Some((left, right)) = text.split_once("..") {
            let left = ori_core::revision::resolve(
                repo,
                &format!("{}^{{commit}}", if left.is_empty() { "HEAD" } else { left }),
            )?;
            let right = ori_core::revision::resolve(
                repo,
                &format!(
                    "{}^{{commit}}",
                    if right.is_empty() { "HEAD" } else { right }
                ),
            )?;
            let excluded = ori_core::revision::reachable_commits(repo, &[left], false)?
                .into_keys()
                .collect::<std::collections::BTreeSet<_>>();
            let all = ori_core::revision::reachable_commits(repo, &[right], false)?;
            let mut ordered = Vec::new();
            fn visit(
                repo: &Repository,
                oid: ObjectId,
                excluded: &std::collections::BTreeSet<ObjectId>,
                seen: &mut std::collections::BTreeSet<ObjectId>,
                output: &mut Vec<ObjectId>,
            ) -> Result<()> {
                if excluded.contains(&oid) || !seen.insert(oid) {
                    return Ok(());
                }
                let commit = ori_core::revision::read_commit(repo, oid)?;
                for parent in commit.parents {
                    visit(repo, parent, excluded, seen, output)?;
                }
                output.push(oid);
                Ok(())
            }
            visit(
                repo,
                right,
                &excluded,
                &mut std::collections::BTreeSet::new(),
                &mut ordered,
            )?;
            for oid in ordered {
                if all.contains_key(&oid) {
                    result.push(oid);
                }
            }
        } else {
            result.push(ori_core::revision::resolve(
                repo,
                &format!("{text}^{{commit}}"),
            )?);
        }
    }
    Ok(result)
}

fn abort_sequence(repo: &Repository) -> Result<()> {
    let state = repo.git_dir.join("sequencer");
    let oid = fs::read_to_string(state.join("abort-safety"))
        .or_else(|_| fs::read_to_string(state.join("head")))
        .map_err(|_| Error::fatal("no cherry-pick or revert in progress"))?;
    let original = ObjectId::from_hex(repo.hash, oid.trim())?;
    let current = repo.resolve_ref("HEAD")?;
    let from = ori_core::revision::read_commit(repo, current)?.tree;
    let to = ori_core::revision::read_commit(repo, original)?.tree;
    let result = ori_core::merge::merge_tree_ids(repo, from, from, to, &MergeOptions::default())?;
    ori_core::merge::apply_worktree_updates(repo, &result)?;
    if repo.resolve_ref("HEAD").ok() != Some(original) {
        let config = Config::read_all(Some(repo))?;
        repo.update_head(
            original,
            &identity(&config, IdentityRole::Committer)?,
            "cherry-pick --abort",
        )?;
    }
    remove_current(repo, false)?;
    remove_current(repo, true)?;
    Ok(())
}
fn restore_head(repo: &Repository) -> Result<()> {
    abort_sequence(repo)
}
fn quit_sequence(repo: &Repository) -> Result<()> {
    fs::remove_dir_all(repo.git_dir.join("sequencer")).ok();
    remove_current(repo, false)?;
    remove_current(repo, true)
}
fn remove_current(repo: &Repository, revert: bool) -> Result<()> {
    let marker = if revert {
        "REVERT_HEAD"
    } else {
        "CHERRY_PICK_HEAD"
    };
    match fs::remove_file(repo.git_dir.join(marker)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
fn write_state(repo: &Repository, name: &str, bytes: &[u8]) -> Result<()> {
    write_lockfile(&repo.git_dir.join(name), bytes)
}
fn identity(config: &Config, role: IdentityRole) -> Result<Identity> {
    build_identity(
        role,
        |key| std::env::var(key).ok(),
        |key| config.value(key).map(str::to_owned),
        || std::env::var("HOSTNAME").ok(),
    )
}
fn short(oid: ObjectId) -> String {
    oid.to_hex()[..7].to_owned()
}
fn subject(message: &[u8]) -> String {
    String::from_utf8_lossy(
        message
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default(),
    )
    .trim()
    .to_owned()
}
