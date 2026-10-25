use std::fs;
use std::path::{Path, PathBuf};

use ori_core::config::Config;
use ori_core::repo::Repository;
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, OptionKind, ParsedArgs, ParsedToken};

pub(super) const USAGE: &str = "usage: git reflog [show|exists|delete|expire|list|drop]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string(None, "format", "format", false, "format the output"),
    Opt::string(None, "pretty", "format", false, "pretty-print the contents"),
    Opt::boolean(
        Some('n'),
        "dry-run",
        false,
        "do not actually prune anything",
    ),
    Opt::boolean(None, "verbose", false, "be verbose"),
    Opt::boolean(
        None,
        "rewrite",
        false,
        "rewrite the old and new object names",
    ),
    Opt::boolean(
        None,
        "updateref",
        false,
        "update the ref with the last entry",
    ),
    Opt::boolean(None, "all", false, "process all available refs"),
    Opt::new(
        None,
        Some("expire"),
        OptionKind::OptionalString,
        false,
        Some("time"),
        "prune entries older than the given time",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let values = parsed
        .arguments
        .iter()
        .map(|arg| {
            arg.to_str()
                .map(str::to_owned)
                .ok_or_else(|| usage("invalid reflog argument"))
        })
        .collect::<Result<Vec<_>>>()?;
    let command_given = matches!(
        parsed.ordered.first(),
        Some(ParsedToken::Argument(value))
            if matches!(value.to_str(), Some("show" | "exists" | "delete" | "expire" | "list" | "write" | "drop"))
    );
    let command = if command_given {
        values[0].as_str()
    } else {
        "show"
    };
    let operands = if command_given {
        &values[1..]
    } else {
        &values[..]
    };
    let repo = Repository::discover()?;
    match command {
        "exists" => {
            reject_unexpected_options(&parsed, &[])?;
            if operands.len() != 1 {
                return Err(usage("reflog exists requires a ref"));
            }
            if log_path(&repo, &operands[0]).is_file() {
                Ok(())
            } else {
                Err(Error::Exit(1, String::new()))
            }
        }
        "list" => {
            reject_unexpected_options(&parsed, &[])?;
            let root = repo.git_dir.join("logs");
            let mut paths = Vec::new();
            collect_files(&root, &root, &mut paths);
            paths.sort();
            for path in paths {
                println!("{}", path.to_string_lossy().replace('\\', "/"));
            }
            Ok(())
        }
        "show" => {
            reject_unexpected_options(&parsed, &["format", "pretty"])?;
            show(&repo, operands, &parsed)
        }
        "delete" => {
            reject_unexpected_options(&parsed, &["dry-run", "verbose", "rewrite", "updateref"])?;
            delete(&repo, operands, &parsed)
        }
        "expire" => {
            reject_unexpected_options(&parsed, &["dry-run", "all", "expire"])?;
            expire(&repo, operands, &parsed)
        }
        "drop" => {
            reject_unexpected_options(&parsed, &["all"])?;
            drop_logs(&repo, operands, &parsed)
        }
        "write" => Err(Error::fatal("reflog write is not supported yet")),
        _ => unreachable!(),
    }
}

fn show(repo: &Repository, args: &[String], parsed: &ParsedArgs) -> Result<()> {
    let format = last_option_value(parsed, &["format", "pretty"])
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "%h %gs".to_owned());
    let name = args.last().map(String::as_str).unwrap_or("HEAD");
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
fn reject_unexpected_options(parsed: &ParsedArgs, allowed: &[&str]) -> Result<()> {
    if let Some(option) = parsed
        .options
        .iter()
        .find(|option| !allowed.contains(&option.name.as_str()))
    {
        return Err(usage(format!(
            "option `--{}' is not valid for this reflog command",
            option.name
        )));
    }
    Ok(())
}

fn last_option_value<'a>(parsed: &'a ParsedArgs, names: &[&str]) -> Option<&'a std::ffi::OsStr> {
    parsed
        .options
        .iter()
        .filter(|option| names.contains(&option.name.as_str()))
        .filter_map(|option| option.value.as_deref())
        .next_back()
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

fn delete(repo: &Repository, args: &[String], parsed: &ParsedArgs) -> Result<()> {
    let dry_run = parsed.is_set("dry-run");
    let verbose = parsed.is_set("verbose");
    let rewrite = parsed.is_set("rewrite");
    let update_ref = parsed.is_set("updateref");
    if args.len() != 1 {
        return Err(usage("reflog delete requires a log entry"));
    }
    let spec = args[0].as_str();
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

fn expire(repo: &Repository, args: &[String], parsed: &ParsedArgs) -> Result<()> {
    let all = parsed.is_set("all");
    let dry_run = parsed.is_set("dry-run");
    let expire_all = parsed
        .value("expire")
        .is_some_and(|value| value.to_string_lossy().starts_with("all"));
    let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
    if !all && refs.is_empty() {
        return Err(usage("reflog expire requires --all or a ref"));
    }
    let mut paths: Vec<PathBuf> = if all {
        let root = repo.git_dir.join("logs");
        let mut list = Vec::new();
        collect_files(&root, &root, &mut list);
        list.into_iter().map(|path| root.join(path)).collect()
    } else {
        refs.into_iter().map(|r| log_path(repo, r)).collect()
    };
    paths.sort();
    let config = Config::read_all(Some(repo))?;
    let expiration = parsed
        .value("expire")
        .map(|value| value.to_string_lossy().into_owned())
        .or_else(|| config.value("gc.reflogExpire").map(str::to_owned))
        .unwrap_or_else(|| "90 days ago".to_owned());
    let expire_at = reflog_expire_timestamp(&expiration)?;
    for path in paths {
        if !path.is_file() || dry_run {
            continue;
        }
        let contents = fs::read(&path).map_err(|error| error.to_string())?;
        let mut retained = Vec::new();
        for line in contents.split_inclusive(|byte| *byte == b'\n') {
            if expire_all || reflog_timestamp(line).is_some_and(|timestamp| timestamp < expire_at) {
                continue;
            }
            retained.extend_from_slice(line);
        }
        ori_core::refs::write_ref_lockfile(&path, &retained)?;
    }
    Ok(())
}

fn reflog_timestamp(line: &[u8]) -> Option<i64> {
    let metadata = std::str::from_utf8(line.split(|byte| *byte == b'\t').next()?).ok()?;
    let mut fields = metadata.split_whitespace().rev();
    fields.next()?; // timezone
    fields.next()?.parse().ok()
}

fn reflog_expire_timestamp(value: &str) -> Result<i64> {
    if value == "all" {
        return Ok(i64::MAX);
    }
    if value == "never" {
        return Ok(i64::MIN);
    }
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64
    };
    if value == "now" {
        return Ok(now().saturating_add(1));
    }
    let words = value.split_whitespace().collect::<Vec<_>>();
    let (amount, unit) = match words.as_slice() {
        [duration] => duration.split_once('.'),
        [amount, unit, "ago"] => Some((*amount, *unit)),
        _ => None,
    }
    .ok_or_else(|| Error::fatal("invalid reflog expiration date"))?;
    let amount = amount
        .parse::<i64>()
        .map_err(|_| Error::fatal("invalid reflog expiration date"))?;
    let unit = unit.trim_end_matches(".ago").trim_end_matches('s');
    let seconds = match unit {
        "minute" => 60,
        "hour" => 60 * 60,
        "day" => 24 * 60 * 60,
        "week" => 7 * 24 * 60 * 60,
        "month" => 30 * 24 * 60 * 60,
        "year" => 365 * 24 * 60 * 60,
        _ => return Err(Error::fatal("invalid reflog expiration date")),
    };
    Ok(now().saturating_sub(amount.saturating_mul(seconds)))
}

fn drop_logs(repo: &Repository, refs: &[String], parsed: &ParsedArgs) -> Result<()> {
    if parsed.is_set("all") {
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
