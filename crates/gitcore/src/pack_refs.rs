//! What `git pack-refs` and `git refs optimize` have in common. Ported from
//! pack-refs.c.

use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::parse_options::*;
use crate::parse_options_cb::opt_string_list;
use crate::refs::{REFS_OPTIMIZE_AUTO, REFS_OPTIMIZE_PRUNE, RefsOptimizeOpts, get_main_ref_store};
use crate::repository::Repository;
use crate::string_list::StringList;
use crate::wildmatch::wildmatch;
use std::cell::{Cell, RefCell};

/// The options for the usage strings of both commands.
#[macro_export]
macro_rules! pack_refs_opts {
    () => {
        "[--all] [--no-prune] [--auto] [--include <pattern>] [--exclude <pattern>]"
    };
}

pub fn pack_refs_core(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    repo: &'static Repository,
    usage_opts: &[&str],
) -> i32 {
    let included_refs = RefCell::new(StringList::new());
    let option_excluded_refs = RefCell::new(StringList::<()>::new());
    let flags = Cell::new(REFS_OPTIMIZE_PRUNE);
    let pack_all = Cell::new(false);
    let opts = [
        opt_bool(0, "all", &pack_all, "pack everything"),
        opt_bit(0, "prune", &flags, "prune loose refs (default)", REFS_OPTIMIZE_PRUNE),
        opt_bit(0, "auto", &flags, "auto-pack refs as needed", REFS_OPTIMIZE_AUTO),
        opt_string_list(0, "include", &included_refs, "pattern", "references to include"),
        opt_string_list(0, "exclude", &option_excluded_refs, "pattern", "references to exclude"),
    ];
    repo_config(Some(repo), &mut git_default_config);
    parse_options(&mut args, prefix, &opts, usage_opts, 0);
    if !args.is_empty() {
        usage_with_options(usage_opts, &opts);
    }
    drop(opts);

    let mut includes = included_refs.into_inner();
    let excludes = option_excluded_refs.into_inner();
    if pack_all.get() {
        includes.append(b"*");
    }
    if includes.is_empty() {
        includes.append(b"refs/tags/*");
    }
    get_main_ref_store(repo).optimize(&RefsOptimizeOpts {
        flags: flags.get(),
        excluded: &|name| excludes.strings().any(|pattern| wildmatch(pattern, name, 0)),
        includes: &includes,
    })
}
