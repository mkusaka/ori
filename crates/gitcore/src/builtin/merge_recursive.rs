//! `git merge-recursive`, `git merge-subtree` and the variants of them. Ported
//! from builtin/merge-recursive.c.

use crate::advice::die_resolve_conflict;
use crate::merge_ort::MergeOptions;
use crate::merge_ort_wrappers::merge_ort_generic;
use crate::object_name::repo_get_oid;
use crate::repository::{Repository, the_repository};
use crate::usage::{b, show_usage_if_asked};
use crate::wrapper::getenv;

const MAX_BASES: usize = 20;

fn better_branch_name(repo: &'static Repository, branch: &[u8]) -> Vec<u8> {
    if branch.len() != repo.hash_algo().hexsz() {
        return branch.to_vec();
    }
    getenv(xstrfmt!("GITHEAD_{}", b(branch))).unwrap_or_else(|| branch.to_vec())
}

pub fn cmd_merge_recursive(
    args: Vec<Vec<u8>>,
    _prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let repo = the_repository();
    let mut o = MergeOptions::new_basic(repo);
    if args[0].ends_with(b"-subtree") {
        o.subtree_shift = Some(Vec::new());
    }

    let usage = format!("git {} <base>... -- <head> <remote> ...", String::from_utf8_lossy(&args[0]));
    show_usage_if_asked(&args, &usage);
    if args.len() < 4 {
        usagef!("{}", usage);
    }

    let mut bases = Vec::new();
    let mut rest = args[1..].iter();
    for arg in &mut rest {
        if let Some(option) = arg.strip_prefix(b"--") {
            if option.is_empty() {
                break;
            }
            if !o.parse(option) {
                die!("unknown option {}", b(arg));
            }
        } else if bases.len() < MAX_BASES {
            let Some(oid) = repo_get_oid(repo, arg) else { die!("could not parse object '{}'", b(arg)) };
            bases.push(oid);
        } else {
            warning!(
                "{}",
                trn!(
                    MAX_BASES as u64,
                    "cannot handle more than {} base. Ignoring {}.",
                    "cannot handle more than {} bases. Ignoring {}.",
                    MAX_BASES,
                    b(arg)
                )
            );
        }
    }
    // "--" "<head>" "<remote>"
    let [branch1, branch2] = rest.as_slice() else { die!("not handling anything other than two heads merge.") };

    if repo.read_index_unmerged() != 0 {
        die_resolve_conflict("merge");
    }

    let [h1, h2] = [branch1, branch2]
        .map(|name| repo_get_oid(repo, name).unwrap_or_else(|| die!("could not resolve ref '{}'", b(name))));
    o.branch1 = better_branch_name(repo, branch1);
    o.branch2 = better_branch_name(repo, branch2);

    if o.verbosity >= 3 {
        printf!(_("Merging {} with {}\n"), b(&o.branch1), b(&o.branch2));
    }

    match merge_ort_generic(&mut o, &h1, &h2, &bases) {
        ..0 => 128, // die() error code
        failed => failed,
    }
}
