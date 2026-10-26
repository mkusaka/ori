mod support;

use support::Twin;

const COMMAND_REGISTRY_SOURCE: &str = include_str!("../src/cmd/mod.rs");

fn registered_commands() -> impl Iterator<Item = &'static str> {
    COMMAND_REGISTRY_SOURCE.lines().filter_map(|line| {
        let line = line.trim();
        line.strip_prefix("name: \"")?.strip_suffix("\",")
    })
}

#[test]
fn every_registered_command_has_git_compatible_help_output() {
    let twin = Twin::new();
    for command in registered_commands() {
        twin.both("", &[command, "-h"]);
    }
}

#[test]
fn init_accepts_bundled_short_options_and_attached_values() {
    let t = Twin::new();
    t.both("", &["init", "-qbmain", "bundled"]);
}

#[test]
fn init_accepts_attached_long_values_and_unique_prefixes() {
    let t = Twin::new();
    t.both(
        "",
        &["init", "--quiet", "--initial-branch=topic", "attached"],
    );
    t.both("", &["init", "-q", "--initial=abbrev", "abbreviated"]);
}

#[test]
fn commit_uses_shared_short_bundle_parsing() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/tracked", "before\n");
    t.fixture("repo", &["add", "tracked"]);
    t.fixture("repo", &["commit", "-q", "-m", "initial"]);
    t.write("repo/tracked", "after\n");
    t.both("repo", &["commit", "-qam", "bundled message"]);
}

#[test]
fn init_supports_negation_and_parse_options_diagnostics() {
    let t = Twin::new();
    t.both("", &["init", "--quiet", "--no-quiet", "--quiet", "negated"]);
    t.both("", &["init", "--unknown-option"]);
    t.both("", &["init", "--s"]);
}

#[test]
fn check_ref_format_options_are_parsed_by_the_registry() {
    let t = Twin::new();
    t.both("", &["check-ref-format", "--branch", "topic"]);
    t.both("", &["check-ref-format", "--no-allow-onelevel", "one"]);
}

#[test]
fn symbolic_ref_options_are_parsed_by_the_registry() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.fixture(
        "repo",
        &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
    );
    t.both("repo", &["symbolic-ref", "--short", "refs/heads/alias"]);
    t.both(
        "repo",
        &["symbolic-ref", "--no-recurse", "refs/heads/alias"],
    );
}

#[test]
fn pack_refs_options_are_parsed_by_the_registry() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.both("repo", &["pack-refs", "--all", "--no-prune"]);
}

#[test]
fn reflog_options_are_parsed_by_the_registry() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.write("repo/file", "content\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "initial"]);
    t.both("repo", &["reflog", "show", "--format=%gs"]);
    t.both("repo", &["reflog", "show", "--pretty=%h"]);
}

#[test]
fn status_short_bundles_and_optional_formats_are_parsed_by_the_registry() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.both("repo", &["status", "-s"]);
    t.both("repo", &["status", "-sz"]);
    t.both("repo", &["status", "--porcelain=v2"]);
    t.both("repo", &["status", "--porcelain=v2", "-uall"]);
    t.both("repo", &["status", "--ignored=matching", "--short"]);
}

#[test]
fn status_long_format_matches_detached_head_wording() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/tracked", "content\n");
    t.fixture("repo", &["add", "tracked"]);
    t.fixture("repo", &["commit", "-q", "-m", "initial"]);
    t.fixture("repo", &["checkout", "--quiet", "--detach", "HEAD"]);
    t.both("repo", &["status"]);
}

#[test]
fn index_tree_options_are_parsed_by_the_registry() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.both("repo", &["write-tree", "--missing-ok", "--prefix="]);
    t.both("repo", &["read-tree", "--empty"]);
}

#[test]
fn checkout_family_options_are_parsed_in_the_registry() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/file", "before\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "initial"]);
    t.both("repo", &["switch", "-c", "topic"]);
    t.both("repo", &["checkout", "-q", "main"]);
    t.write("repo/file", "changed\n");
    t.both("repo", &["restore", "--worktree", "--", "file"]);
    t.both("repo", &["reset", "--soft", "HEAD"]);
}

#[test]
fn update_index_options_are_parsed_in_the_registry() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.write("repo/file", "content\n");
    t.fixture("repo", &["add", "file"]);
    t.both("repo", &["update-index", "--assume-unchanged", "file"]);
    t.both("repo", &["update-index", "--no-assume-unchanged", "file"]);
    t.both("repo", &["update-index", "--show-index-version"]);
}

#[test]
fn history_and_diff_options_are_parsed_in_the_registry() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"]);
    t.write("repo/file", "before\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "initial"]);
    t.write("repo/file", "after\n");
    t.both("repo", &["diff", "--stat"]);
    t.both("repo", &["diff", "--name-only"]);
    t.both("repo", &["log", "--oneline", "-1"]);
    t.both("repo", &["rev-list", "--count", "HEAD"]);
}

#[test]
fn refs_subcommands_use_preparsed_options() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.write("repo/file", "content\n");
    t.fixture("repo", &["add", "file"]);
    t.fixture("repo", &["commit", "-q", "-m", "initial"]);
    t.both("repo", &["refs", "list", "--format=%(refname)"]);
    t.both("repo", &["refs", "verify", "--strict"]);
}
