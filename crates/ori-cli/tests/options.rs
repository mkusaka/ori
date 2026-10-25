mod support;

use support::Twin;

#[test]
fn init_help_is_differential_and_bundled_options_are_accepted() {
    let t = Twin::new();
    t.both("", &["init", "-h"]);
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
