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
fn init_help_and_unknown_options_match_reference_output() {
    let t = Twin::new();
    t.both("", &["init", "--not-an-option"]);
    t.both("", &["init", "-h"]);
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

#[test]
fn init_with_empty_template_creates_the_same_git_dir_layout_as_git() {
    use std::process::Command;
    let root = std::env::temp_dir().join(format!("ori-empty-template-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let layout = |program: &std::path::Path, name: &str| {
        let status = Command::new(program)
            .args(["init", "-q", "--template=", name])
            .current_dir(&root)
            .env("HOME", &root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_TEMPLATE_DIR")
            .status()
            .unwrap();
        assert!(status.success());
        let mut entries = std::fs::read_dir(root.join(name).join(".git"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        entries.sort();
        entries
    };
    let want = layout(&support::reference_git(), "git");
    let got = layout(std::path::Path::new(env!("CARGO_BIN_EXE_ori")), "ori");
    std::fs::remove_dir_all(&root).unwrap();
    assert_eq!(got, want);
}
