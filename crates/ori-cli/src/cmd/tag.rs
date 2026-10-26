use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::process::Command;

use ori_core::config::Config;
use ori_core::ident::{IdentityRole, build_identity};
use ori_core::object::typed::Tag;
use ori_core::object::{GitObject, ObjectKind};
use ori_core::refs::{ExpectedValue, RefChange, RefValue, valid_refname};
use ori_core::repo::Repository;
use ori_core::wildmatch::{WM_CASEFOLD, wildmatch_str};
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs};
use super::plumbing::resolve_object_name;

pub(super) const USAGE: &str = "usage: git tag [-a | -s | -u <key-id>] [-f] [-m <msg> | -F <file>] [<tagname> [<commit> | <object>]]\n   or: git tag -d <tagname>...\n   or: git tag -l [-n[<num>]] [--contains <commit>] [--no-contains <commit>] [--points-at <object>] [--column[=<options>]] [--sort=<key>] [--format=<format>] [<pattern>...]\n   or: git tag -v [--format=<format>] <tagname>...";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(Some('l'), "list", false, "list tag names"),
    Opt::boolean(Some('d'), "delete", false, "delete tags"),
    Opt::boolean(Some('f'), "force", false, "replace the tag if it exists"),
    Opt::boolean(Some('a'), "annotate", false, "make an annotated tag object"),
    Opt::string(Some('m'), "message", "message", false, "tag message"),
    Opt::new(
        Some('n'),
        None,
        OptionKind::OptionalString,
        false,
        Some("num"),
        "print <n> lines of the tag message",
    ),
    Opt::boolean(
        Some('i'),
        "ignore-case",
        false,
        "sorting and filtering are case insensitive",
    ),
    Opt::boolean(Some('v'), "verify", false, "verify tag signatures"),
    Opt::boolean(None, "create-reflog", false, "create a reflog"),
    Opt::string(
        None,
        "cleanup",
        "mode",
        false,
        "specify how tag messages are cleaned up",
    ),
    Opt::string_list(
        None,
        "trailer",
        "token[:=]value",
        false,
        "add a trailer to the tag message",
    ),
    Opt::string(None, "format", "format", false, "format the output"),
    Opt::string_list(None, "sort", "key", false, "field name to sort on"),
    Opt::boolean(None, "no-sort", false, "cancel sorting settings"),
    Opt::optional(None, "column", "options", true, "list tags in columns"),
    Opt::new(
        None,
        Some("color"),
        OptionKind::OptionalString,
        true,
        Some("when"),
        "respect color when formatting output",
    ),
    Opt::boolean(
        None,
        "omit-empty",
        false,
        "do not output a newline after empty formatted refs",
    ),
    Opt::boolean(Some('e'), "edit", false, "force edit of tag message"),
    Opt::boolean(None, "no-sign", false, "do not GPG-sign the tag"),
    Opt::boolean(Some('s'), "sign", false, "make a GPG-signed tag"),
    Opt::string(
        Some('u'),
        "local-user",
        "key-id",
        false,
        "use a specific GPG key",
    ),
    Opt::string(Some('F'), "file", "file", false, "read message from file"),
    Opt::optional(
        None,
        "merged",
        "commit",
        false,
        "print only tags merged into the commit",
    ),
    Opt::optional(
        None,
        "no-merged",
        "commit",
        false,
        "print only tags not merged into the commit",
    ),
    Opt::optional(
        None,
        "contains",
        "commit",
        false,
        "print only tags containing the commit",
    ),
    Opt::optional(
        None,
        "no-contains",
        "commit",
        false,
        "print only tags not containing the commit",
    ),
    Opt::optional(None, "with", "commit", false, "synonym for --contains"),
    Opt::optional(
        None,
        "without",
        "commit",
        false,
        "synonym for --no-contains",
    ),
    Opt::optional(
        None,
        "points-at",
        "object",
        false,
        "print only tags of the object",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    let list = parsed.is_set("list")
        || parsed.boolean("format").unwrap_or(false)
        || parsed.boolean("n").unwrap_or(false)
        || parsed.is_set("ignore-case")
        || [
            "merged",
            "no-merged",
            "contains",
            "no-contains",
            "with",
            "without",
            "points-at",
        ]
        .iter()
        .any(|name| parsed.boolean(name).is_some());
    let delete = parsed.is_set("delete");
    let force = parsed.is_set("force");
    let trailers = parsed
        .values("trailer")
        .iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let explicit_edit = parsed.is_set("edit");
    let annotate = parsed.is_set("annotate")
        || parsed.value("message").is_some()
        || parsed.value("file").is_some()
        || !trailers.is_empty()
        || explicit_edit;
    let verify = parsed.is_set("verify");
    let requested_create_reflog = parsed.is_set("create-reflog");
    let ignore_case = parsed.is_set("ignore-case");
    let message = parsed
        .value("message")
        .map(|value| value.to_string_lossy().into_owned());
    let file = parsed.value("file");
    let edit = explicit_edit || annotate && message.is_none() && file.is_none();
    let format = parsed
        .value("format")
        .map(|value| value.to_string_lossy().into_owned());
    let (sorts, _) = parsed_sort_keys(&parsed);
    let lines = parsed
        .value("n")
        .and_then(|value| value.to_string_lossy().parse().ok())
        .unwrap_or_else(|| usize::from(parsed.boolean("n").unwrap_or(false)));
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    if parsed.is_set("sign") || parsed.value("local-user").is_some() {
        return Err(Error::fatal("signed tags are not supported by this build"));
    }
    if message.is_some() && file.is_some() || parsed.values("message").len() > 1 {
        return Err(usage("only one of -m or -F can be used"));
    }
    let positional = parsed
        .arguments
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let repo = Repository::discover()?;
    let create_reflog = requested_create_reflog
        || Config::read_all(Some(&repo))?
            .value("core.logAllRefUpdates")
            .is_some_and(|value| value.eq_ignore_ascii_case("always"));
    for option in &parsed.options {
        if !matches!(
            option.name.as_str(),
            "merged" | "no-merged" | "contains" | "no-contains"
        ) {
            continue;
        }
        let explicit = option
            .value
            .as_ref()
            .map(|value| value.to_string_lossy().into_owned());
        let target = explicit.clone().or_else(|| positional.first().cloned());
        if let Some(target) = target
            && !resolves_to_commit(&repo, &target)
        {
            return Err(Error::fatal(format!("'{target}' is not a commit")));
        }
    }
    if (delete && (annotate || message.is_some() || list || verify))
        || (list && (annotate || message.is_some() || force || verify))
        || (parsed.boolean("contains").is_some()
            && parsed.boolean("no-contains").is_some()
            && parsed.value("contains").is_none()
            && parsed.value("no-contains").is_none()
            && positional.is_empty())
        || ((annotate || force) && positional.is_empty())
    {
        return Err(usage("incompatible tag modes"));
    }
    if delete {
        return delete_tags(&repo, &positional);
    }
    if verify {
        return Err(Error::fatal(
            "tag signature verification is not supported by this build",
        ));
    }
    if list || positional.is_empty() {
        return list_tags(
            &repo,
            &positional,
            lines,
            format.as_deref(),
            ignore_case,
            &sorts,
            &parsed,
        );
    }
    if positional.len() > 2 {
        return Err(usage("too many arguments"));
    }
    let name = &positional[0];
    if name == "HEAD" || !valid_refname(&format!("refs/tags/{name}"), false, false) {
        return Err(Error::fatal(format!("'{name}' is not a valid tag name")));
    }
    let refname = format!("refs/tags/{name}");
    let exists = repo.ref_exists(&refname)?;
    if exists && !force {
        return Err(Error::fatal(format!("tag '{name}' already exists")));
    }
    let file_message = parsed
        .value("file")
        .map(|path| {
            if path == "-" {
                let mut message = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut message)
                    .map(|_| message)
                    .map_err(ori_core::Error::from)
            } else {
                fs::read_to_string(path).map_err(ori_core::Error::from)
            }
        })
        .transpose()?;
    let target_name = positional.get(1).map(String::as_str).unwrap_or("HEAD");
    let target = resolve_object_name(&repo, target_name)?;
    let target_object = repo.read_object(&target)?;
    if target_object.kind == ObjectKind::Tag
        && Config::read_all(Some(&repo))?
            .value("advice.nestedTag")
            .is_none_or(ori_core::config::is_true)
    {
        eprintln!("hint: You have created a nested tag. The object referred to by your new tag is");
        eprintln!("hint: already a tag. If you meant to tag the object that it points to, use:");
        eprintln!("hint:");
        eprintln!("hint: \tgit tag -f {name} {target_name}^{{}}");
        eprintln!("hint: Disable this message with \"git config set advice.nestedTag false\"");
    }
    let oid = if annotate || message.is_some() {
        let config = Config::read_all(Some(&repo))?;
        let identity = build_identity(
            IdentityRole::Committer,
            |key| std::env::var(key).ok(),
            |key| config.value(key).map(str::to_owned),
            || std::env::var("HOSTNAME").ok(),
        )?;
        let mut data = format!(
            "object {target}\ntype {}\ntag {name}\ntagger {}\n\n",
            target_object.kind.as_str(),
            identity.to_string_lossy()
        )
        .into_bytes();
        let mut msg = message.clone().or(file_message).unwrap_or_default();
        if msg.is_empty()
            && edit
            && force
            && exists
            && let Some(RefValue::Oid(old_oid)) = repo.read_ref_value(&refname)?
            && let Ok(old_object) = repo.read_object(&old_oid)
            && old_object.kind == ObjectKind::Tag
        {
            msg = String::from_utf8_lossy(&old_object.data)
                .split_once("\n\n")
                .map(|(_, body)| body.to_owned())
                .unwrap_or_default();
        }
        if !trailers.is_empty() {
            if msg.is_empty() && edit {
                msg.push('\n');
            }
            if !msg.is_empty() {
                while msg.ends_with('\n') {
                    msg.pop();
                }
                msg.push_str("\n\n");
            }
            for trailer in &trailers {
                let (key, value) = trailer
                    .split_once('=')
                    .or_else(|| trailer.split_once(':'))
                    .unwrap_or((trailer, ""));
                msg.push_str(key.trim());
                msg.push_str(": ");
                msg.push_str(value.trim_start());
                msg.push('\n');
            }
        }
        if edit {
            msg = edit_tag_message(&repo, &msg)?;
        }
        let cleanup = parsed
            .value("cleanup")
            .and_then(|value| value.to_str())
            .unwrap_or("strip");
        let msg = cleanup_tag_message(&msg, cleanup)?;
        if edit && msg.is_empty() {
            return Err(Error::fatal("no tag message?"));
        }
        data.extend_from_slice(msg.as_bytes());
        repo.write_object(&GitObject {
            kind: ObjectKind::Tag,
            data,
        })?
    } else {
        target
    };
    let reflog_message = if create_reflog {
        Some(tag_reflog_message(&repo, target)?)
    } else {
        None
    };
    let change = RefChange {
        name: refname,
        new_value: Some(RefValue::Oid(oid)),
        expected: if exists {
            ExpectedValue::Any
        } else {
            ExpectedValue::Missing
        },
        verify_only: false,
        no_deref: true,
        create_reflog,
    };
    repo.apply_ref_transaction(&[change], reflog_message.as_deref())?;
    if edit {
        let _ = fs::remove_file(repo.git_dir.join("TAG_EDITMSG"));
    }
    Ok(())
}

fn tag_reflog_message(repo: &Repository, target: ori_core::ObjectId) -> Result<String> {
    let commit_oid = ori_core::revision::resolve_commit(repo, &target.to_string())?;
    let commit = ori_core::revision::read_commit(repo, commit_oid)?;
    let subject = String::from_utf8_lossy(&commit.message)
        .lines()
        .next()
        .unwrap_or("")
        .to_owned();
    let full_oid = commit_oid.to_hex();
    let short_oid = &full_oid[..7.min(full_oid.len())];
    let date = ori_core::date::format_date(
        commit.committer.date,
        "short",
        commit.committer.date.timestamp,
    )?;
    Ok(format!("tag: tagging {short_oid} ({subject}, {date})"))
}

fn tag_ref_points_at(
    repo: &Repository,
    mut oid: ori_core::ObjectId,
    wanted: ori_core::ObjectId,
) -> bool {
    for _ in 0..32 {
        if oid == wanted {
            return true;
        }
        let Ok(object) = repo.read_object(&oid) else {
            return false;
        };
        if object.kind != ObjectKind::Tag {
            return false;
        }
        let Ok(tag) = Tag::parse(&object.data, repo.hash) else {
            return false;
        };
        oid = tag.object;
    }
    false
}

fn cleanup_tag_message(message: &str, mode: &str) -> Result<String> {
    if mode == "verbatim" {
        return Ok(message.to_owned());
    }
    if !matches!(mode, "strip" | "whitespace") {
        return Err(usage(format!("unknown cleanup mode {mode}")));
    }
    let mut lines = Vec::new();
    for line in message
        .lines()
        .map(str::trim_end)
        .filter(|line| mode != "strip" || !line.starts_with('#'))
    {
        if line.is_empty() && lines.last().is_some_and(String::is_empty) {
            continue;
        }
        lines.push(line.to_owned());
    }
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    if lines.is_empty() {
        return Ok(String::new());
    }
    Ok(format!("{}\n", lines.join("\n")))
}

fn edit_tag_message(repo: &Repository, message: &str) -> Result<String> {
    let config = Config::read_all(Some(repo)).ok();
    let editor = std::env::var("GIT_EDITOR")
        .ok()
        .or_else(|| {
            config
                .as_ref()
                .and_then(|config| config.value("core.editor").map(str::to_owned))
        })
        .or_else(|| std::env::var("VISUAL").ok())
        .or_else(|| std::env::var("EDITOR").ok())
        .unwrap_or_else(|| "vi".to_owned());
    let cwd = repo.worktree.as_deref().unwrap_or_else(|| Path::new("."));
    let path = repo.git_dir.join("TAG_EDITMSG");
    let initial = if message.is_empty() {
        "\n# Write a tag message\n# Lines starting with '#' will be ignored.\n".to_owned()
    } else {
        message.to_owned()
    };
    fs::write(&path, initial).map_err(Error::from)?;
    let status = Command::new("sh")
        .arg("-c")
        .arg("exec $GIT_EDITOR \"$1\"")
        .arg("ori-tag-editor")
        .arg(&path)
        .env("GIT_EDITOR", editor)
        .current_dir(cwd)
        .status()
        .map_err(Error::from)?;
    if !status.success() {
        return Err(Error::fatal("there was a problem with the editor"));
    }
    fs::read_to_string(path).map_err(Error::from)
}

fn parsed_sort_keys(parsed: &ParsedArgs) -> (Vec<String>, bool) {
    let mut keys = Vec::new();
    let mut no_sort = false;
    for option in &parsed.options {
        match option.name.as_str() {
            "no-sort" => {
                keys.clear();
                no_sort = true;
            }
            "sort" => {
                if let Some(value) = &option.value {
                    keys.push(value.to_string_lossy().into_owned());
                }
            }
            _ => {}
        }
    }
    (keys, no_sort)
}

fn resolve_column_mode(repo: &Repository, parsed: &ParsedArgs) -> Option<String> {
    let config = Config::read_all(Some(repo)).ok()?;
    let explicit = parsed
        .value("column")
        .map(|value| value.to_string_lossy().into_owned());
    let tag_config = config.value("column.tag").unwrap_or("");
    let ui_config = config.value("column.ui").unwrap_or("");
    let requested = explicit.as_deref().unwrap_or(if parsed.is_set("column") {
        "column"
    } else {
        tag_config
    });
    let mode = column_tokens(requested)
        .into_iter()
        .find(|mode| matches!(*mode, "column" | "row" | "dense"))
        .or_else(|| {
            column_tokens(ui_config)
                .into_iter()
                .find(|mode| matches!(*mode, "column" | "row" | "dense"))
        })?;
    let dense =
        column_tokens(requested).contains(&"dense") || column_tokens(ui_config).contains(&"dense");
    let mode = if mode == "dense" { "row" } else { mode };
    Some(if dense {
        format!("{mode}-dense")
    } else {
        mode.to_owned()
    })
}

fn column_tokens(value: &str) -> Vec<&str> {
    value
        .split([',', ' ', '\t'])
        .filter(|part| !part.is_empty())
        .collect()
}

fn list_tags(
    repo: &Repository,
    patterns: &[String],
    lines: usize,
    format: Option<&str>,
    ignore_case: bool,
    sorts: &[String],
    parsed: &ParsedArgs,
) -> Result<()> {
    let column_mode = if lines == 0 && format.is_none() {
        resolve_column_mode(repo, parsed)
    } else {
        None
    };
    if parsed.is_set("column") && lines > 0 {
        return Err(usage("--column and --verbose are incompatible"));
    }
    let reachability = [
        "merged",
        "no-merged",
        "contains",
        "no-contains",
        "with",
        "without",
        "points-at",
    ]
    .iter()
    .any(|name| parsed.boolean(name).is_some());
    if format.is_some() || lines == 0 && reachability && column_mode.is_none() {
        let output_format = format.unwrap_or("%(refname:strip=2)");
        let mut args = vec![OsString::from(format!("--format={output_format}"))];
        args.extend(
            sorts
                .iter()
                .map(|sort| OsString::from(format!("--sort={sort}"))),
        );
        if parsed.is_set("no-sort") && sorts.is_empty() {
            args.push(OsString::from("--no-sort"));
        }
        if parsed.is_set("color") {
            let color = parsed
                .value("color")
                .and_then(|value| value.to_str())
                .map_or_else(|| "--color".to_owned(), |value| format!("--color={value}"));
            args.push(OsString::from(color));
        } else {
            args.push(OsString::from("--color=auto"));
        }
        if ignore_case {
            args.push(OsString::from("--ignore-case"));
        }
        if parsed.is_set("omit-empty") {
            args.push(OsString::from("--omit-empty"));
        }
        let mut list_patterns = patterns.to_vec();
        for option in &parsed.options {
            if matches!(
                option.name.as_str(),
                "merged"
                    | "no-merged"
                    | "contains"
                    | "no-contains"
                    | "with"
                    | "without"
                    | "points-at"
            ) {
                let name = match option.name.as_str() {
                    "with" => "contains",
                    "without" => "no-contains",
                    other => other,
                };
                if let Some(value) = &option.value {
                    args.push(OsString::from(format!(
                        "--{name}={}",
                        value.to_string_lossy()
                    )));
                } else if let Some(candidate) = list_patterns.first() {
                    let valid = if name == "points-at" {
                        resolve_object_name(repo, candidate).is_ok()
                    } else {
                        ori_core::revision::resolve_commit(repo, candidate).is_ok()
                    };
                    if valid {
                        args.push(OsString::from(format!("--{name}={candidate}")));
                        list_patterns.remove(0);
                    } else {
                        args.push(OsString::from(format!("--{name}")));
                    }
                } else if name == "points-at" {
                    args.push(OsString::from("--points-at=HEAD"));
                } else {
                    args.push(OsString::from(format!("--{name}")));
                }
            }
        }
        if list_patterns.is_empty() {
            args.push(OsString::from("refs/tags"));
        } else {
            args.extend(
                list_patterns
                    .iter()
                    .map(|pattern| OsString::from(format!("refs/tags/{pattern}"))),
            );
        }
        return super::for_each_ref::run_args(&args);
    }
    let config_sorts = if sorts.is_empty() && !parsed.is_set("no-sort") {
        Config::read_all(Some(repo))?
            .get_all("tag.sort")
            .into_iter()
            .map(|entry| entry.value_or_true().to_owned())
            .collect::<Vec<_>>()
    } else {
        sorts.to_vec()
    };
    for sort in &config_sorts {
        super::for_each_ref::validate_sort_spec(sort)?;
    }
    let mut filter_args = parsed.clone();
    for option in &mut filter_args.options {
        if option.name == "with" {
            option.name = "contains".to_owned();
        } else if option.name == "without" {
            option.name = "no-contains".to_owned();
        }
    }
    let mut patterns = patterns.to_vec();
    for filter in [
        "merged",
        "no-merged",
        "contains",
        "no-contains",
        "points-at",
    ] {
        let missing_value = filter_args
            .options
            .iter()
            .any(|option| option.name == filter && option.value.is_none());
        if missing_value && let Some(candidate) = patterns.first() {
            let valid = if filter == "points-at" {
                resolve_object_name(repo, candidate).is_ok()
            } else {
                resolves_to_commit(repo, candidate)
            };
            if valid
                && let Some(option) = filter_args
                    .options
                    .iter_mut()
                    .rev()
                    .find(|option| option.name == filter && option.value.is_none())
            {
                option.value = Some(candidate.into());
                patterns.remove(0);
            }
        }
    }
    let flags = if ignore_case { WM_CASEFOLD } else { 0 };
    let mut refs = repo
        .enumerate_refs()?
        .into_iter()
        .filter_map(|(name, oid)| {
            name.strip_prefix("refs/tags/")
                .map(|short| (format!("refs/tags/{short}"), oid))
        })
        .collect::<Vec<_>>();
    let points_at = filter_args
        .options
        .iter()
        .filter(|option| option.name == "points-at")
        .map(|option| {
            option
                .value
                .as_deref()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_else(|| "HEAD".to_owned())
        })
        .map(|value| resolve_object_name(repo, &value))
        .collect::<Result<Vec<_>>>()?;
    refs.retain(|(name, oid)| {
        let short = name.strip_prefix("refs/tags/").unwrap_or(name);
        (patterns.is_empty() || patterns.iter().any(|p| wildmatch_str(p, short, flags)))
            && (points_at.is_empty()
                || points_at
                    .iter()
                    .any(|wanted| tag_ref_points_at(repo, *oid, *wanted)))
    });
    super::for_each_ref::filter_reachability(repo, &mut refs, &filter_args)?;
    if config_sorts.is_empty() && ignore_case {
        refs.sort_by(|a, b| {
            a.0.to_lowercase()
                .cmp(&b.0.to_lowercase())
                .then_with(|| a.0.cmp(&b.0))
        });
    } else {
        super::for_each_ref::sort_ref_rows_with_case(repo, &mut refs, &config_sorts, ignore_case);
    }
    if let Some(mode) = column_mode {
        let names = refs
            .iter()
            .map(|(full_name, _)| {
                full_name
                    .strip_prefix("refs/tags/")
                    .unwrap_or(full_name)
                    .to_owned()
            })
            .collect::<Vec<_>>();
        let width = std::env::var("COLUMNS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(77);
        for line in super::for_each_ref::render_columns(&names, &mode, width) {
            println!("{line}");
        }
        return Ok(());
    }
    for (full_name, oid) in refs {
        let name = full_name
            .strip_prefix("refs/tags/")
            .unwrap_or(&full_name)
            .to_owned();
        if lines == 0 {
            println!("{name}");
            continue;
        }
        let object = repo.read_object(&oid).ok();
        let text = object
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.data).into_owned())
            .unwrap_or_default();
        let message = match object.as_ref().map(|object| object.kind) {
            Some(ObjectKind::Tag) => text
                .split_once("\n\n")
                .map(|(_, body)| body.trim_start_matches('\n'))
                .unwrap_or("")
                .to_owned(),
            Some(ObjectKind::Commit) => text
                .split_once("\n\n")
                .map(|(_, body)| body)
                .unwrap_or("")
                .to_owned(),
            _ => String::new(),
        };
        let selected = message.lines().take(lines).collect::<Vec<_>>();
        let first = selected.first().copied().unwrap_or("");
        print!("{name:<15} {first}");
        for line in selected.iter().skip(1) {
            print!("\n    {line}");
        }
        println!();
    }
    Ok(())
}

fn delete_tags(repo: &Repository, names: &[String]) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    for name in names {
        let refname = format!("refs/tags/{name}");
        let Some(RefValue::Oid(oid)) = repo.read_ref_value(&refname)? else {
            return Err(Error::fatal(format!("tag '{name}' not found")));
        };
        repo.apply_ref_transaction(
            &[RefChange {
                name: refname.clone(),
                new_value: None,
                expected: ExpectedValue::Oid(oid),
                verify_only: false,
                no_deref: true,
                create_reflog: false,
            }],
            None,
        )?;
        let _ = fs::remove_file(repo.common_dir.join("logs").join(&refname));
        println!(
            "Deleted tag '{name}' (was {})",
            oid.to_string().chars().take(7).collect::<String>()
        );
    }
    Ok(())
}
fn resolves_to_commit(repo: &Repository, value: &str) -> bool {
    let Ok(mut oid) = resolve_object_name(repo, value) else {
        return false;
    };
    for _ in 0..32 {
        let Ok(object) = repo.read_object(&oid) else {
            return false;
        };
        match object.kind {
            ObjectKind::Commit => return true,
            ObjectKind::Tag => {
                let Ok(tag) = ori_core::object::typed::Tag::parse(&object.data, repo.hash) else {
                    return false;
                };
                oid = tag.object;
            }
            _ => return false,
        }
    }
    false
}

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!(
        "error: {}\nusage: git tag [-a] [-f] [-m <msg>] <tagname> [<object>]",
        message.into()
    ))
}
