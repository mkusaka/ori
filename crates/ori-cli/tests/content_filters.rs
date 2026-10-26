mod support;
use support::Twin;

#[test]
fn one_shot_filters_transform_checkin_and_checkout_content() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/.gitattributes", b"*.txt filter=rot13\n")
        .fixture(
            "repo",
            &["config", "filter.rot13.clean", "tr a-zA-Z n-za-mN-ZA-M"],
        )
        .fixture(
            "repo",
            &["config", "filter.rot13.smudge", "tr a-zA-Z n-za-mN-ZA-M"],
        )
        .write("repo/message.txt", b"Hello filter\n");

    t.both("repo", &["add", "."]);
    t.both("repo", &["cat-file", "blob", ":message.txt"]);
    t.both("repo", &["commit", "-q", "-m", "filtered"]);
    t.write("repo/message.txt", b"overwrite\n");
    t.both("repo", &["checkout", "--", "message.txt"]);
    t.assert_same_state("repo");
}

#[test]
fn required_filter_failures_do_not_stage_unfiltered_content() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/.gitattributes", b"*.txt filter=broken\n")
        .fixture("repo", &["config", "filter.broken.clean", "false"])
        .fixture("repo", &["config", "filter.broken.required", "true"])
        .write("repo/message.txt", b"must not be stored\n");

    t.both("repo", &["add", "message.txt"]);
    t.assert_same_state("repo");
}

#[test]
fn text_eol_and_ident_conversions_survive_checkout_and_status() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/.gitattributes", b"*.txt text eol=crlf ident\n")
        .write("repo/message.txt", b"first\n$Id$\n");

    t.both("repo", &["add", "."]);
    let stored = t.both("repo", &["cat-file", "blob", ":message.txt"]);
    assert_eq!(stored.stdout, "first\n$Id$\n");
    t.both("repo", &["commit", "-q", "-m", "converted"]);
    t.write("repo/message.txt", b"overwrite\n");
    t.both("repo", &["checkout", "--", "message.txt"]);
    t.both("repo", &["status", "--short"]);
    t.assert_same_state("repo");
}

#[test]
fn working_tree_encoding_converts_utf16le_bom_to_utf8_and_back() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write(
            "repo/.gitattributes",
            b"*.utf16 text working-tree-encoding=UTF-16LE-BOM\n",
        )
        .write(
            "repo/message.utf16",
            [0xff, 0xfe, b'h', 0, b'i', 0, b'\n', 0],
        );

    t.both("repo", &["add", "."]);
    let stored = t.both("repo", &["cat-file", "blob", ":message.utf16"]);
    assert_eq!(stored.stdout, "hi\n");
    t.both("repo", &["commit", "-q", "-m", "encoded"]);
    t.write("repo/message.utf16", b"overwrite");
    t.both("repo", &["checkout", "--", "message.utf16"]);
    t.both("repo", &["status", "--short"]);
    t.assert_same_state("repo");
}

#[test]
fn long_running_process_filter_handshakes_and_handles_clean_and_smudge() {
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.build/git/t/helper/test-tool")
        .display()
        .to_string();
    let process = format!("{helper} rot13-filter --log=/dev/null clean smudge");
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/.gitattributes", b"*.filtered filter=protocol\n")
        .fixture("repo", &["config", "filter.protocol.process", &process])
        .fixture("repo", &["config", "filter.protocol.required", "true"])
        .write("repo/message.filtered", b"Hello process filter\n");

    t.both("repo", &["add", "."]);
    t.both("repo", &["commit", "-q", "-m", "processed"]);
    t.write("repo/message.filtered", b"overwrite\n");
    t.both("repo", &["checkout", "--", "message.filtered"]);
    t.both("repo", &["status", "--short"]);
    t.assert_same_state("repo");
}

#[test]
fn one_shot_filter_substitutes_shell_quoted_pathnames_for_percent_f() {
    let path = "message with 'quotes' and $dollar.txt";
    let full_path = format!("repo/{path}");
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/.gitattributes", b"*.txt filter=path\n")
        .write(
            "repo/show-filter-path.sh",
            b"cat >/dev/null\nprintf 'argc: %s %s\\n' \"$#\" \"$1\"\n",
        )
        .fixture(
            "repo",
            &[
                "config",
                "filter.path.smudge",
                "sh ./show-filter-path.sh %f",
            ],
        )
        .write(&full_path, b"initial content\n");

    t.both("repo", &["add", "."]);
    t.both("repo", &["commit", "-q", "-m", "quoted path"]);
    t.write(&full_path, b"overwrite\n");
    t.both("repo", &["checkout", "--", path]);
    t.both("repo", &["add", path]);
    let stored = t.both("repo", &["cat-file", "blob", &format!(":{path}")]);
    assert_eq!(stored.stdout, format!("argc: 1 {path}\n"));
    t.assert_same_state("repo");
}

#[test]
fn process_filter_delays_and_retrieves_checkout_content() {
    let helper = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../.build/git/t/helper/test-tool")
        .display()
        .to_string();
    let process = format!("{helper} rot13-filter --log=/dev/null clean smudge delay");
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/.gitattributes", b"*.filtered filter=delayed\n")
        .fixture("repo", &["config", "filter.delayed.process", &process])
        .fixture("repo", &["config", "filter.delayed.required", "true"])
        .write("repo/message-delay10.filtered", b"Hello delayed filter\n");

    t.both("repo", &["add", "."]);
    t.both("repo", &["commit", "-q", "-m", "delayed"]);
    t.write("repo/message-delay10.filtered", b"overwrite\n");
    t.both("repo", &["checkout", "--", "message-delay10.filtered"]);
    t.both("repo", &["status", "--short"]);
    t.assert_same_state("repo");
}

#[test]
fn non_required_filter_failure_passes_original_bytes_through() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/.gitattributes", b"*.txt filter=optional\n")
        .fixture("repo", &["config", "filter.optional.clean", "false"])
        .write("repo/message.txt", b"unchanged on filter failure\n");

    t.both("repo", &["add", "message.txt"]);
    let stored = t.both("repo", &["cat-file", "blob", ":message.txt"]);
    assert_eq!(stored.stdout, "unchanged on filter failure\n");
    t.assert_same_state("repo");
}

#[test]
fn safecrlf_errors_and_warnings_follow_the_configured_policy() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .fixture("repo", &["config", "core.autocrlf", "true"])
        .fixture("repo", &["config", "core.safecrlf", "true"])
        .write("repo/unsafe.txt", b"line one\nline two\n");

    t.both("repo", &["add", "unsafe.txt"]);
    t.assert_same_state("repo");

    let warning = Twin::new();
    warning
        .fixture("", &["init", "-q", "-b", "main", "repo"])
        .fixture("repo", &["config", "core.autocrlf", "input"])
        .fixture("repo", &["config", "core.safecrlf", "warn"])
        .write("repo/unsafe.txt", b"line one\r\nline two\r\n");
    warning.both("repo", &["add", "unsafe.txt"]);
    warning.assert_same_state("repo");
}

#[test]
fn add_renormalize_recleans_tracked_files_after_attribute_changes() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "-b", "main", "repo"])
        .write("repo/line-endings.txt", b"one\r\ntwo\r\n")
        .fixture("repo", &["add", "."])
        .fixture("repo", &["commit", "-q", "-m", "before attributes"])
        .write("repo/.gitattributes", b"*.txt text=auto\n");

    t.both("repo", &["add", "--renormalize", "."]);
    let stored = t.both("repo", &["cat-file", "blob", ":line-endings.txt"]);
    assert_eq!(stored.stdout, "one\ntwo\n");
    t.assert_same_state("repo");
}
