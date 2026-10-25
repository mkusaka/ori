use std::ffi::OsString;

use ori_core::refs::valid_refname;
use ori_core::{Error, Result};

pub fn run(args: &[OsString]) -> Result<()> {
    let mut normalize = false;
    let mut allow_onelevel = false;
    let mut refspec = false;
    let mut branch = false;
    let mut branch_value_pending = false;
    let mut name = None;
    let mut ended = false;
    for arg in args {
        let text = arg.to_str().ok_or_else(|| usage("non-UTF-8 refname"))?;
        if branch_value_pending {
            name = Some(text.to_owned());
            branch_value_pending = false;
            continue;
        }
        if !ended && text == "--" {
            ended = true;
            continue;
        }
        if !ended {
            match text {
                "--normalize" | "--print" => normalize = true,
                "--allow-onelevel" => allow_onelevel = true,
                "--no-allow-onelevel" => allow_onelevel = false,
                "--refspec-pattern" => refspec = true,
                "--branch" => {
                    branch = true;
                    branch_value_pending = true;
                }
                "-h" | "--help" => return Err(Error::UsageHelp(format!("{USAGE}\n"))),
                _ if text.starts_with('-') => {
                    return Err(usage(format!("unknown option `{text}'")));
                }
                _ => {
                    if name.replace(text.to_owned()).is_some() {
                        return Err(usage("too many arguments"));
                    }
                }
            }
        } else if name.replace(text.to_owned()).is_some() {
            return Err(usage("too many arguments"));
        }
    }
    if branch_value_pending {
        return Err(usage("--branch requires a branch name"));
    }
    let Some(mut name) = name else {
        return Err(usage("refname is required"));
    };
    if branch {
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
    if !valid_refname(&name, branch || allow_onelevel, refspec) {
        return Err(Error::Exit(1, String::new()));
    }
    if normalize || branch {
        println!(
            "{}",
            if branch {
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

const USAGE: &str = "usage: git check-ref-format [--normalize] [--[no-]allow-onelevel] [--refspec-pattern] <refname>\n   or: git check-ref-format --branch <branchname-shorthand>";

fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!("error: {}\n{USAGE}", message.into()))
}
