use std::ffi::OsString;
use std::fs;

use ori_core::config::Config;
use ori_core::ident::{IdentityRole, build_identity};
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
    Opt::string(None, "format", "format", false, "format the output"),
    Opt::string_list(None, "sort", "key", false, "field name to sort on"),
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
    Opt::string_list(
        None,
        "merged",
        "commit",
        false,
        "print only tags merged into the commit",
    ),
    Opt::string_list(
        None,
        "no-merged",
        "commit",
        false,
        "print only tags not merged into the commit",
    ),
    Opt::string_list(
        None,
        "contains",
        "commit",
        false,
        "print only tags containing the commit",
    ),
    Opt::string_list(
        None,
        "no-contains",
        "commit",
        false,
        "print only tags not containing the commit",
    ),
    Opt::string_list(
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
        || parsed.is_set("ignore-case");
    let delete = parsed.is_set("delete");
    let force = parsed.is_set("force");
    let annotate = parsed.is_set("annotate") || parsed.value("message").is_some();
    let verify = parsed.is_set("verify");
    let create_reflog = parsed.is_set("create-reflog");
    let ignore_case = parsed.is_set("ignore-case");
    let message = parsed
        .value("message")
        .map(|value| value.to_string_lossy().into_owned());
    let format = parsed
        .value("format")
        .map(|value| value.to_string_lossy().into_owned());
    let sorts = parsed
        .values("sort")
        .into_iter()
        .map(|value| value.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let lines = parsed
        .value("n")
        .and_then(|value| value.to_string_lossy().parse().ok())
        .unwrap_or_else(|| usize::from(parsed.boolean("n").unwrap_or(false)));
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    if parsed.is_set("sign")
        || parsed.value("local-user").is_some()
        || parsed.value("file").is_some()
    {
        return Err(Error::fatal(
            "signed tags and tag message files are not supported by this build",
        ));
    }
    if [
        "merged",
        "no-merged",
        "contains",
        "no-contains",
        "points-at",
    ]
    .iter()
    .any(|name| !parsed.values(name).is_empty())
    {
        return Err(Error::fatal(
            "tag reachability filtering is not supported by this build",
        ));
    }
    let positional = parsed
        .arguments
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let repo = Repository::discover()?;
    if (delete && (annotate || message.is_some() || list || verify))
        || (list && (annotate || message.is_some() || force))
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
    let target_name = positional.get(1).map(String::as_str).unwrap_or("HEAD");
    let target = resolve_object_name(&repo, target_name)?;
    let target_object = repo.read_object(&target)?;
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
        let mut msg = message.clone().unwrap_or_default();
        while msg.ends_with('\n') {
            msg.pop();
        }
        data.extend_from_slice(msg.as_bytes());
        data.push(b'\n');
        repo.write_object(&GitObject {
            kind: ObjectKind::Tag,
            data,
        })?
    } else {
        target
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
    repo.apply_ref_transaction(&[change], message.as_deref())
}

fn list_tags(
    repo: &Repository,
    patterns: &[String],
    lines: usize,
    format: Option<&str>,
    ignore_case: bool,
    sorts: &[String],
) -> Result<()> {
    if let Some(format) = format {
        let mut args = vec![
            OsString::from(format!("--format={format}")),
            OsString::from("refs/tags"),
        ];
        args.extend(
            sorts
                .iter()
                .map(|sort| OsString::from(format!("--sort={sort}"))),
        );
        args.extend(patterns.iter().map(OsString::from));
        return super::for_each_ref::run_args(&args);
    }
    let config_sorts = if sorts.is_empty() {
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
    let flags = if ignore_case { WM_CASEFOLD } else { 0 };
    let mut refs = repo
        .enumerate_refs()?
        .into_iter()
        .filter_map(|(name, oid)| {
            name.strip_prefix("refs/tags/")
                .map(|short| (short.to_owned(), oid))
        })
        .collect::<Vec<_>>();
    refs.retain(|(name, _)| {
        patterns.is_empty() || patterns.iter().any(|p| wildmatch_str(p, name, flags))
    });
    if config_sorts.is_empty() {
        refs.sort_by(|a, b| {
            if ignore_case {
                a.0.to_lowercase()
                    .cmp(&b.0.to_lowercase())
                    .then_with(|| a.0.cmp(&b.0))
            } else {
                a.0.cmp(&b.0)
            }
        });
    } else {
        let refs = &mut refs;
        let full_refs = refs
            .iter()
            .map(|(short, oid)| (format!("refs/tags/{short}"), *oid))
            .collect::<Vec<_>>();
        let mut full_refs = full_refs;
        super::for_each_ref::sort_ref_rows(repo, &mut full_refs, &config_sorts);
        let order = full_refs
            .into_iter()
            .map(|(name, _)| name.strip_prefix("refs/tags/").unwrap_or(&name).to_owned())
            .collect::<Vec<_>>();
        refs.sort_by_key(|(short, _)| order.iter().position(|n| n == short).unwrap_or(usize::MAX));
    }
    for (name, oid) in refs {
        if lines == 0 {
            println!("{name}");
            continue;
        }
        let object = repo.read_object(&oid).ok();
        let text = object
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.data).into_owned())
            .unwrap_or_default();
        let message = if object.as_ref().is_some_and(|o| o.kind == ObjectKind::Tag) {
            text.split_once("\n\n")
                .map(|(_, body)| body.trim().to_owned())
                .unwrap_or_default()
        } else {
            super::branch::commit_subject(text.as_bytes())
        };
        let subject = message.lines().take(lines).collect::<Vec<_>>().join(" ");
        println!("{name:<15} {subject}");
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
fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!(
        "error: {}\nusage: git tag [-a] [-f] [-m <msg>] <tagname> [<object>]",
        message.into()
    ))
}
