use std::ffi::OsString;
use std::fs;
use std::path::Path;

use ori_core::config::write_lockfile;
use ori_core::repo::Repository;
use ori_core::{Error, Result};

pub fn run(args: &[OsString]) -> Result<()> {
    let mut quiet = false;
    let mut short = false;
    let mut delete = false;
    let mut names = Vec::new();
    for arg in args {
        let text = arg
            .to_str()
            .ok_or_else(|| Error::Usage("error: invalid symbolic-ref argument".into()))?;
        match text {
            "-q" | "--quiet" => quiet = true,
            "--short" => short = true,
            "-d" | "--delete" => delete = true,
            "--" | "--no-recurse" => (),
            _ if text.starts_with('-') => {
                return Err(Error::Usage(format!(
                    "error: unknown option `{}`",
                    text.trim_start_matches('-')
                )));
            }
            _ => names.push(text),
        }
    }
    let Some(name) = names.first() else {
        return Err(Error::Usage("error: refname is required".into()));
    };
    let repo = Repository::discover()?;
    let path = if *name == "HEAD" {
        repo.git_dir.join("HEAD")
    } else if name.starts_with("refs/") {
        repo.common_dir.join(name)
    } else {
        repo.git_dir.join(name)
    };
    if delete {
        if !path.exists() {
            return Err(Error::Exit(1, String::new()));
        }
        fs::remove_file(path)?;
        return Ok(());
    }
    if let Some(target) = names.get(1) {
        if !target.starts_with("refs/") {
            return Err(Error::fatal(
                "refusing to create a symbolic ref with a non-fully qualified name",
            ));
        }
        write_lockfile(&path, format!("ref: {target}\n").as_bytes())?;
        return Ok(());
    }
    let text = fs::read_to_string(&path).map_err(|_| Error::Exit(1, String::new()))?;
    let Some(target) = text.trim().strip_prefix("ref: ") else {
        return Err(if quiet {
            Error::Exit(1, String::new())
        } else {
            Error::Exit(1, format!("fatal: ref {name} is not a symbolic ref"))
        });
    };
    if short {
        println!("{}", target.strip_prefix("refs/heads/").unwrap_or(target));
    } else {
        println!("{target}");
    }
    let _ = Path::new(target);
    Ok(())
}
