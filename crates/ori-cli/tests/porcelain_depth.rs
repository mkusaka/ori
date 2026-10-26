mod support;

use support::Twin;

#[test]
fn interpret_trailers_parses_and_unfolds_the_trailer_block() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.both_stdin(
        "repo",
        &["interpret-trailers", "--parse"],
        b"subject\n\nbody\n\nReviewed-by: Alice\n  Example\nSigned-off-by: Bob\n",
    );
}

#[test]
fn interpret_trailers_applies_alias_and_duplicate_policy() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .fixture("repo", &["config", "trailer.sign.key", "Signed-off-by"])
        .fixture(
            "repo",
            &["config", "trailer.sign.ifexists", "addIfDifferent"],
        );
    t.both_stdin(
        "repo",
        &[
            "interpret-trailers",
            "--trailer=sign: Alice",
            "--trailer=sign: Bob",
        ],
        b"subject\n\nbody\n\nSigned-off-by: Alice\n",
    );
}

#[test]
fn interpret_trailers_only_trailers_does_not_include_message_body() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"]);
    t.both_stdin(
        "repo",
        &["interpret-trailers", "--only-trailers"],
        b"subject\n\nbody\n\nReviewed-by: Alice\n",
    );
}

#[test]
fn interpret_trailers_uses_the_configured_alias_separator() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .fixture("repo", &["config", "trailer.separators", ":="])
        .fixture("repo", &["config", "trailer.ack.key", "Acked-by= "]);
    t.both_stdin(
        "repo",
        &["interpret-trailers", "--trailer=Acked-by: Alice"],
        b"subject\n\nbody\n",
    );
}

#[test]
fn var_reports_the_configured_default_pager() {
    let t = Twin::new();
    t.fixture("", &["init", "-q", "repo"])
        .fixture("repo", &["config", "core.pager", "cat"]);
    t.both("repo", &["var", "GIT_PAGER"]);
}
