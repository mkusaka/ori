mod support;
use support::Twin;

#[test]
fn init_creates_repository_and_honors_initial_branch() {
    let t = Twin::new();
    t.both("", &["init", "-q", "-b", "main", "repo"]);
    t.both(
        "repo",
        &[
            "rev-parse",
            "--git-dir",
            "--show-toplevel",
            "--show-object-format",
        ],
    );
}

#[test]
fn init_copies_user_template_files() {
    let t = Twin::new();
    t.write("templates/nested/sample", b"template\n");
    t.both("", &["init", "-q", "--template=templates", "repo"]);
    t.assert_same_state("repo");
}

#[test]
fn init_help_and_unknown_options_use_usage_exit_status() {
    use std::process::Command;
    let t = Twin::new();
    t.both("", &["init", "--not-an-option"]);
    let output = Command::new(env!("CARGO_BIN_EXE_ori"))
        .args(["init", "-h"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(129));
    assert!(output.stdout.starts_with(b"usage: git init "));
    assert!(output.stderr.is_empty());
}

#[test]
fn config_get_set_and_typed_values() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.both("repo", &["config", "set", "example.enabled", "yes"]);
    t.both("repo", &["config", "--bool", "--get", "example.enabled"]);
    t.both("repo", &["config", "--get", "example.enabled"]);
    t.assert_same_state("repo");
}

#[test]
fn rev_parse_reports_discovery_from_nested_directory() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.mkdir("repo/sub/child");
    t.both(
        "repo/sub/child",
        &[
            "rev-parse",
            "--git-dir",
            "--show-toplevel",
            "--show-prefix",
            "--show-cdup",
            "--is-inside-work-tree",
            "--is-bare-repository",
        ],
    );
}

#[test]
fn exec_path_is_the_directory_containing_ori() {
    use std::process::Command;
    let output = Command::new(env!("CARGO_BIN_EXE_ori"))
        .arg("--exec-path")
        .output()
        .unwrap();
    assert!(output.status.success());
    let expected = std::path::Path::new(env!("CARGO_BIN_EXE_ori"))
        .parent()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), expected);
}
