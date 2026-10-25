use ori_core::refs::valid_refname;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str = "usage: git check-ref-format [--normalize] [--[no-]allow-onelevel] [--refspec-pattern] <refname>\n   or: git check-ref-format --branch <branchname-shorthand>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(None, "normalize", false, "normalize refname"),
    Opt::boolean(None, "print", false, "print normalized refname"),
    Opt::boolean(None, "allow-onelevel", true, "allow a one-level refname"),
    Opt::boolean(None, "refspec-pattern", false, "allow a refspec pattern"),
    Opt::string(
        None,
        "branch",
        "branchname-shorthand",
        false,
        "validate a branch name",
    ),
    Opt::boolean(Some('h'), "help", false, "show the help"),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    let normalize = parsed.is_set("normalize") || parsed.is_set("print");
    let allow_onelevel = parsed.is_set("allow-onelevel");
    let refspec = parsed.is_set("refspec-pattern");
    let branch = parsed.value("branch");
    let branch_mode = branch.is_some();
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let mut names = parsed.arguments.iter();
    let mut name = branch
        .map(|value| value.to_str().ok_or_else(|| usage("non-UTF-8 refname")))
        .transpose()?
        .map(str::to_owned);
    for value in names.by_ref() {
        let text = value.to_str().ok_or_else(|| usage("non-UTF-8 refname"))?;
        if name.replace(text.to_owned()).is_some() {
            return Err(usage("too many arguments"));
        }
    }
    let Some(mut name) = name else {
        return Err(usage("refname is required"));
    };
    if branch_mode {
        if name.starts_with('-') {
            return Err(Error::fatal(format!("'{name}' is not a valid branch name")));
        }
        if name.starts_with("@{-") {
            return Err(Error::Exit(1, String::new()));
        }
        name = format!("refs/heads/{name}");
    } else if normalize {
        name = normalize_refname(&name);
    }
    if !valid_refname(&name, branch_mode || allow_onelevel, refspec) {
        return Err(Error::Exit(1, String::new()));
    }
    if normalize || branch_mode {
        println!(
            "{}",
            if branch_mode {
                name.strip_prefix("refs/heads/").unwrap_or(&name)
            } else {
                &name
            }
        );
    }
    Ok(())
}

fn normalize_refname(name: &str) -> String {
    name.trim_start_matches('/')
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}\n{USAGE}", message.into()))
}
