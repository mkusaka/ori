pub mod add;
pub mod branch;
pub mod check_attr;
pub mod check_ignore;
pub mod check_ref_format;
pub mod checkout;
pub mod checkout_index;
pub mod clean;
pub mod commit;
pub mod config;
pub mod diff;
pub mod for_each_ref;
pub mod history_commands;
pub mod ls_files;
pub mod mv;
pub mod object_commands;
pub mod options;
pub mod pack_refs;
pub mod plumbing;
pub mod read_tree;
pub mod reflog;
pub mod refs;
pub mod rev_parse;
pub mod revision_names;
pub mod rm;
pub mod status;
pub mod symbolic_ref;
pub mod tag;
pub mod tree_commands;
pub mod update_index;
pub mod update_ref;
pub mod worktree;
pub mod write_tree;
use ori_core::{Error, Result};
use std::ffi::OsString;

type Handler = fn(&[OsString]) -> Result<()>;

/// Every builtin command, sorted by name. Registering a command is one line.
const COMMANDS: &[(&str, Handler)] = &[
    ("add", add::run),
    ("branch", branch::run),
    ("cat-file", plumbing::cat_file),
    ("check-attr", check_attr::run),
    ("check-ignore", check_ignore::run),
    ("check-ref-format", check_ref_format::run),
    ("checkout", checkout::checkout),
    ("checkout-index", checkout_index::run),
    ("clean", clean::run),
    ("commit", commit::run),
    ("commit-tree", tree_commands::commit_tree),
    ("config", config::run),
    ("describe", revision_names::describe),
    ("diff", diff::run),
    ("diff-files", diff::diff_files),
    ("diff-index", diff::diff_index),
    ("diff-tree", diff::diff_tree),
    ("for-each-ref", for_each_ref::run),
    ("hash-object", plumbing::hash_object),
    ("init", plumbing::init),
    ("log", |args| history_commands::log(args, false)),
    ("ls-files", ls_files::run),
    ("ls-tree", tree_commands::ls_tree),
    ("merge-base", history_commands::merge_base),
    ("mktag", tree_commands::mktag),
    ("mktree", tree_commands::mktree),
    ("mv", mv::run),
    ("name-rev", revision_names::name_rev),
    ("pack-refs", pack_refs::run),
    ("read-tree", read_tree::run),
    ("reflog", reflog::run),
    ("refs", refs::run),
    ("reset", checkout::reset),
    ("restore", checkout::restore),
    ("rev-list", history_commands::rev_list),
    ("rev-parse", rev_parse::run),
    ("rm", rm::run),
    ("show", |args| history_commands::log(args, true)),
    ("show-ref", plumbing::show_ref),
    ("status", status::run),
    ("switch", checkout::switch),
    ("symbolic-ref", symbolic_ref::run),
    ("tag", tag::run),
    ("update-index", update_index::run),
    ("update-ref", update_ref::run),
    ("write-tree", write_tree::run),
];

pub fn is_builtin(command: &str) -> bool {
    COMMANDS
        .binary_search_by_key(&command, |(name, _)| name)
        .is_ok()
}

pub fn dispatch(command: &str, args: &[OsString]) -> Result<()> {
    match COMMANDS.binary_search_by_key(&command, |(name, _)| name) {
        Ok(i) => (COMMANDS[i].1)(args),
        Err(_) => Err(Error::Exit(
            1,
            format!("git: '{command}' is not a git command. See 'git --help'."),
        )),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn commands_are_sorted_and_unique() {
        assert!(super::COMMANDS.windows(2).all(|w| w[0].0 < w[1].0));
    }
}
