use ori_core::Error;
use ori_core::date::Date;
use ori_core::ident::{Identity, IdentityRole, build_identity, parse_identity};

#[test]
fn parses_and_serializes_git_identity_line() {
    let ident = parse_identity(b"Alice Example <alice@example.test> 123456789 +0530").unwrap();
    assert_eq!(ident.name, b"Alice Example");
    assert_eq!(ident.email, b"alice@example.test");
    assert_eq!(ident.date, Date::new(123_456_789, 330));
    assert_eq!(
        ident.to_bytes(),
        b"Alice Example <alice@example.test> 123456789 +0530"
    );
}

#[test]
fn parses_identity_with_git_crud_whitespace_and_angle_brackets() {
    let ident = parse_identity(b"  Alice <>  < <> alice@example.test <> >  0 +0000\n").unwrap();
    assert_eq!(ident.name, b"Alice");
    assert_eq!(ident.email, b"alice@example.test");
    assert_eq!(ident.date, Date::new(0, 0));
}

#[test]
fn preserves_non_utf8_identity_bytes() {
    let ident = parse_identity(b"\xff <x\xfe> 1 +0000").unwrap();
    assert_eq!(ident.name, b"\xff");
    assert_eq!(ident.email, b"x\xfe");
    assert_eq!(ident.to_bytes(), b"\xff <x\xfe> 1 +0000");
}

#[test]
fn identity_parser_is_lenient_about_name_and_email_content() {
    let ident = parse_identity(b"A\tB <not an address> -1 -0030").unwrap();
    assert_eq!(ident.name, b"A\tB");
    assert_eq!(ident.email, b"not an address");
    assert_eq!(ident.date, Date::new(-1, -30));
    assert!(parse_identity(b"missing-fields").is_err());
}

fn make_identity(
    role: IdentityRole,
    environment: &[(&str, &str)],
    config: &[(&str, &str)],
    hostname: Option<&str>,
) -> Result<Identity, Error> {
    build_identity(
        role,
        |key| {
            environment
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        },
        |key| {
            config
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        },
        || hostname.map(str::to_owned),
    )
}

#[test]
fn builds_author_and_committer_from_environment_and_config() {
    let author = make_identity(
        IdentityRole::Author,
        &[
            ("GIT_AUTHOR_NAME", "Environment Author"),
            ("GIT_AUTHOR_EMAIL", "env@example.test"),
            ("GIT_AUTHOR_DATE", "@0 +0000"),
        ],
        &[
            ("author.name", "Configured Author"),
            ("author.email", "cfg@example.test"),
        ],
        Some("host"),
    )
    .unwrap();
    assert_eq!(author.name, b"Environment Author");
    assert_eq!(author.email, b"env@example.test");
    assert_eq!(author.date, Date::new(0, 0));

    let committer = make_identity(
        IdentityRole::Committer,
        &[("GIT_COMMITTER_DATE", "@123456789 +0130")],
        &[
            ("user.name", "Default User"),
            ("user.email", "user@example.test"),
            ("committer.name", "Specific Committer"),
            ("committer.email", "commit@example.test"),
        ],
        Some("host"),
    )
    .unwrap();
    assert_eq!(committer.name, b"Specific Committer");
    assert_eq!(committer.email, b"commit@example.test");
    assert_eq!(committer.date, Date::new(123_456_789, 90));
}

#[test]
fn identity_config_precedence_email_and_hostname_fallback() {
    let from_config = make_identity(
        IdentityRole::Author,
        &[],
        &[
            ("user.name", "User"),
            ("user.email", "user@example.test"),
            ("author.name", "Author"),
            ("author.email", "author@example.test"),
        ],
        Some("host.test"),
    )
    .unwrap();
    assert_eq!(from_config.name, b"Author");
    assert_eq!(from_config.email, b"author@example.test");

    let from_email_env = make_identity(
        IdentityRole::Committer,
        &[("EMAIL", "email-env@example.test")],
        &[("user.name", "User")],
        Some("host.test"),
    )
    .unwrap();
    assert_eq!(from_email_env.name, b"User");
    assert_eq!(from_email_env.email, b"email-env@example.test");

    let hostname = make_identity(
        IdentityRole::Author,
        &[("USER", "login")],
        &[("user.name", "Configured Display Name")],
        Some("host.test"),
    )
    .unwrap();
    assert_eq!(hostname.name, b"Configured Display Name");
    assert_eq!(hostname.email, b"login@host.test");

    let explicit_empty = make_identity(
        IdentityRole::Author,
        &[("GIT_AUTHOR_NAME", "Alice"), ("GIT_AUTHOR_EMAIL", "")],
        &[("user.email", "configured@example.test")],
        Some("host.test"),
    )
    .unwrap();
    assert_eq!(explicit_empty.email, b"");
}

#[test]
fn missing_identity_reports_git_unknown_identity_block() {
    let error = make_identity(
        IdentityRole::Author,
        &[],
        &[("user.useConfigOnly", "true")],
        None,
    )
    .unwrap_err();
    assert_eq!(error.exit_code(), 128);
    assert_eq!(
        error.to_string(),
        concat!(
            "Author identity unknown\n\n",
            "*** Please tell me who you are.\n\n",
            "Run\n\n",
            "  git config --global user.email \"you@example.com\"\n",
            "  git config --global user.name \"Your Name\"\n\n",
            "to set your account's default identity.\n",
            "Omit --global to set the identity only in this repository.\n\n",
            "fatal: no email was given and auto-detection is disabled"
        )
    );
}
