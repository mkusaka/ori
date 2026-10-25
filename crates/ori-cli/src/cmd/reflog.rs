use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use ori_core::repo::Repository;
use ori_core::{Error, Result};

pub fn run(args: &[OsString]) -> Result<()> {
    let mut values = args
        .iter()
        .map(|a| a.to_str().ok_or_else(|| usage("invalid reflog argument")))
        .collect::<Result<Vec<_>>>()?;
    if values.is_empty()
        || !matches!(
            values[0],
            "show" | "exists" | "delete" | "expire" | "list" | "write" | "drop"
        )
    {
        values.insert(0, "show");
    }
    let command = values[0];
    let repo = Repository::discover()?;
    match command {
        "exists" => {
            if values.len() != 2 {
                return Err(usage("reflog exists requires a ref"));
            }
            if log_path(&repo, values[1]).is_file() {
                Ok(())
            } else {
                Err(Error::Exit(1, String::new()))
            }
        }
        "list" => {
            let root = repo.git_dir.join("logs");
            let mut paths = Vec::new();
            collect_files(&root, &root, &mut paths);
            paths.sort();
            for path in paths {
                println!("{}", path.to_string_lossy().replace('\\', "/"));
            }
            Ok(())
        }
        "show" => show(&repo, &values[1..]),
        "delete" => delete(&repo, &values[1..]),
        "expire" => expire(&repo, &values[1..]),
        "drop" => drop_logs(&repo, &values[1..]),
        "write" => Err(Error::fatal("reflog write is not supported yet")),
        _ => unreachable!(),
    }
}

fn show(repo: &Repository, args: &[&str]) -> Result<()> {
    let mut format = "%h %gs".to_owned();
    let mut name = "HEAD";
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        if let Some(value) = arg
            .strip_prefix("--format=")
            .or_else(|| arg.strip_prefix("--pretty="))
        {
            format = value.to_owned();
        } else if matches!(arg, "--format" | "--pretty") {
            i += 1;
            format = args
                .get(i)
                .ok_or_else(|| usage("missing format"))?
                .to_string();
        } else if arg.starts_with('-') {
            return Err(usage(format!("unsupported reflog option `{arg}'")));
        } else {
            name = arg;
        }
        i += 1;
    }
    let path = log_path(repo, name);
    let data =
        fs::read(&path).map_err(|_| Error::Exit(128, format!("fatal: no reflog for '{name}'")))?;
    let entries = parse_entries(&data);
    for (index, entry) in entries.iter().rev().enumerate() {
        let out = format_reflog(&format, name, index, entry);
        println!("{out}");
    }
    Ok(())
}

#[derive(Clone)]
struct Entry {
    old: String,
    new: String,
    ident: String,
    message: String,
}
fn parse_entries(data: &[u8]) -> Vec<Entry> {
    data.split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let first = line.iter().position(|b| *b == b' ')?;
            let second = line[first + 1..].iter().position(|b| *b == b' ')? + first + 1;
            let tab = line.iter().position(|b| *b == b'\t');
            Some(Entry {
                old: String::from_utf8_lossy(&line[..first]).into_owned(),
                new: String::from_utf8_lossy(&line[first + 1..second]).into_owned(),
                ident: String::from_utf8_lossy(&line[second + 1..tab.unwrap_or(line.len())])
                    .into_owned(),
                message: tab
                    .map(|i| String::from_utf8_lossy(&line[i + 1..]).into_owned())
                    .unwrap_or_default(),
            })
        })
        .collect()
}
fn format_reflog(format: &str, name: &str, index: usize, entry: &Entry) -> String {
    let abbreviated = entry.new.chars().take(7).collect::<String>();
    let mut out = String::new();
    let mut chars = format.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('H') => out.push_str(&entry.new),
            Some('h') => out.push_str(&abbreviated),
            Some('g') => match chars.next() {
                Some('s') => out.push_str(&entry.message),
                Some('D') => out.push_str(&format!("{name}@{{{index}}}")),
                Some('d') => out.push_str(&format!("@{{{index}}}")),
                Some('n') => out.push_str(entry.ident.split(" <").next().unwrap_or("")),
                Some('e') => out.push_str(
                    entry
                        .ident
                        .split('<')
                        .nth(1)
                        .and_then(|v| v.split('>').next())
                        .unwrap_or(""),
                ),
                _ => out.push_str("%g"),
            },
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

fn delete(repo: &Repository, args: &[&str]) -> Result<()> {
    let mut dry_run = false;
    let mut verbose = false;
    let mut rewrite = false;
    let mut update_ref = false;
    let mut spec = None;
    for arg in args {
        match *arg {
            "-n" | "--dry-run" => dry_run = true,
            "--verbose" => verbose = true,
            "--rewrite" => rewrite = true,
            "--updateref" => update_ref = true,
            _ if arg.starts_with('-') => return Err(usage(format!("unknown option `{arg}'"))),
            _ => spec = Some(*arg),
        }
    }
    let spec = spec.ok_or_else(|| usage("reflog delete requires a log entry"))?;
    let (name, index) = parse_specifier(spec)?;
    let path = log_path(repo, name);
    let data = fs::read(&path).map_err(|_| Error::Exit(1, String::new()))?;
    let mut entries = parse_entries(&data);
    if index >= entries.len() {
        return Err(Error::Exit(1, String::new()));
    }
    let offset = entries.len() - 1 - index;
    if verbose {
        eprintln!("{}@{{{index}}}: {}", name, entries[offset].message);
    }
    if !dry_run {
        entries.remove(offset);
        if rewrite && offset < entries.len() {
            entries[offset].old = entries
                .get(offset.wrapping_sub(1))
                .map(|e| e.new.clone())
                .unwrap_or_else(|| "0".repeat(repo.hash.size() * 2));
        }
        write_entries(&path, &entries)?;
        if update_ref && let Some(last) = entries.last() {
            let id = ori_core::ObjectId::from_hex(repo.hash, &last.new)?;
            repo.apply_ref_transaction(
                &[ori_core::refs::RefChange::update(
                    name,
                    ori_core::refs::RefValue::Oid(id),
                )],
                None,
            )?;
        }
    }
    Ok(())
}

fn expire(repo: &Repository, args: &[&str]) -> Result<()> {
    let all = args.contains(&"--all");
    let mut dry_run = false;
    let mut refs = Vec::new();
    let mut expire_all = false;
    for arg in args {
        if *arg == "--dry-run" || *arg == "-n" {
            dry_run = true;
        } else if arg.starts_with("--expire=all") {
            expire_all = true;
        } else if !arg.starts_with('-') {
            refs.push(*arg);
        }
    }
    if !all && refs.is_empty() {
        return Err(usage("reflog expire requires --all or a ref"));
    }
    let mut paths = if all {
        let mut list = Vec::new();
        collect_files(
            &repo.git_dir.join("logs"),
            &repo.git_dir.join("logs"),
            &mut list,
        );
        list
    } else {
        refs.into_iter().map(|r| log_path(repo, r)).collect()
    };
    paths.sort();
    if expire_all && !dry_run {
        for path in paths {
            write_entries(&path, &[])?;
        }
    }
    Ok(())
}

fn drop_logs(repo: &Repository, refs: &[&str]) -> Result<()> {
    if refs.contains(&"--all") {
        let root = repo.git_dir.join("logs");
        let mut paths = Vec::new();
        collect_files(&root, &root, &mut paths);
        for path in paths {
            fs::remove_file(path).map_err(|e| e.to_string())?;
        }
    } else {
        for name in refs {
            let path = log_path(repo, name);
            match fs::remove_file(path) {
                Ok(()) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                Err(e) => return Err(e.to_string().into()),
            }
        }
    }
    Ok(())
}

fn parse_specifier(value: &str) -> Result<(&str, usize)> {
    let Some((name, index)) = value.rsplit_once("@{") else {
        return Err(usage("invalid reflog entry"));
    };
    let index = index
        .strip_suffix('}')
        .ok_or_else(|| usage("invalid reflog entry"))?
        .parse::<usize>()
        .map_err(|_| usage("only numeric reflog selectors are supported"))?;
    Ok((name, index))
}
fn write_entries(path: &Path, entries: &[Entry]) -> Result<()> {
    let mut data = Vec::new();
    for e in entries {
        data.extend_from_slice(
            format!("{} {} {}\t{}\n", e.old, e.new, e.ident, e.message).as_bytes(),
        );
    }
    ori_core::refs::write_ref_lockfile(path, &data)
}
fn log_path(repo: &Repository, name: &str) -> PathBuf {
    if name == "HEAD" {
        return repo.git_dir.join("logs/HEAD");
    }
    let (base, rel) = if name.starts_with("refs/bisect/") || name.starts_with("refs/worktree/") {
        (
            repo.git_dir.join("logs/refs"),
            name.strip_prefix("refs/").unwrap_or(name),
        )
    } else if name.starts_with("refs/") {
        (
            repo.common_dir.join("logs/refs"),
            name.strip_prefix("refs/").unwrap_or(name),
        )
    } else {
        (repo.common_dir.join("logs/refs/heads"), name)
    };
    base.join(rel)
}
fn collect_files(root: &Path, current: &Path, result: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            collect_files(root, &path, result);
        } else {
            result.push(
                path.strip_prefix(root)
                    .map(Path::to_path_buf)
                    .unwrap_or(path),
            );
        }
    }
}
fn usage(message: impl Into<String>) -> Error {
    Error::Usage(format!(
        "error: {}\nusage: git reflog [show|exists|delete|expire]",
        message.into()
    ))
}
