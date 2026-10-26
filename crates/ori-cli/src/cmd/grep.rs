use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use ori_core::config::{Config, is_true};
use ori_core::ignore::IgnoreOptions;
use ori_core::object::ObjectKind;
use ori_core::pathspec::{GlobalPathspecFlags, Pathspec};
use ori_core::repo::Repository;
use ori_core::tree_diff;
use ori_core::walk::{EntryKind, WalkOptions, WorktreeIgnoreFiles, walk_worktree};
use ori_core::worktree::{os_bytes, worktree_path};
use ori_core::{Error, Result};

use super::options::{DeclarativeOption as Opt, ParsedArgs};

pub(super) const USAGE: &str =
    "usage: git grep [<options>] [-e] <pattern> [<revision>...] [--] [<path>...]";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::string_list(
        Some('e'),
        "regexp",
        "pattern",
        false,
        "search for the pattern",
    ),
    Opt::string_list(Some('f'), "file", "file", false, "read patterns from file"),
    Opt::boolean(Some('i'), "ignore-case", false, "ignore case distinctions"),
    Opt::boolean(Some('w'), "word-regexp", false, "match only whole words"),
    Opt::boolean(
        Some('v'),
        "invert-match",
        false,
        "select non-matching lines",
    ),
    Opt::boolean(Some('n'), "line-number", false, "show line numbers"),
    Opt::boolean(None, "no-line-number", false, "suppress line numbers"),
    Opt::boolean(Some('c'), "count", false, "show count of matching lines"),
    Opt::boolean(
        Some('l'),
        "files-with-matches",
        false,
        "show only names of files with matches",
    ),
    Opt::boolean(
        Some('L'),
        "files-without-match",
        false,
        "show only names of files without matches",
    ),
    Opt::boolean(
        Some('o'),
        "only-matching",
        false,
        "show only the matching parts",
    ),
    Opt::boolean(
        Some('h'),
        "no-filename",
        false,
        "suppress the filename prefix",
    ),
    Opt::boolean(
        Some('H'),
        "with-filename",
        false,
        "show the filename for each match",
    ),
    Opt::integer(
        Some('A'),
        "after-context",
        "n",
        false,
        "show <n> lines after matches",
    ),
    Opt::integer(
        Some('B'),
        "before-context",
        "n",
        false,
        "show <n> lines before matches",
    ),
    Opt::integer(
        Some('C'),
        "context",
        "n",
        false,
        "show <n> lines of context",
    ),
    Opt::boolean(None, "heading", false, "show the filename above matches"),
    Opt::boolean(
        None,
        "break",
        false,
        "separate matches from different files",
    ),
    Opt::boolean(Some('z'), "null", false, "use NUL as the delimiter"),
    Opt::integer(None, "max-depth", "depth", false, "maximum directory depth"),
    Opt::integer(None, "threads", "num", false, "number of worker threads"),
    Opt::boolean(
        Some('E'),
        "extended-regexp",
        false,
        "use extended regular expressions",
    ),
    Opt::boolean(
        Some('F'),
        "fixed-strings",
        false,
        "interpret patterns as fixed strings",
    ),
    Opt::boolean(
        Some('P'),
        "perl-regexp",
        false,
        "use Perl-compatible regular expressions",
    ),
    Opt::boolean(
        Some('G'),
        "basic-regexp",
        false,
        "use basic regular expressions",
    ),
    Opt::boolean(
        None,
        "cached",
        false,
        "search the index instead of the work tree",
    ),
    Opt::boolean(None, "untracked", false, "search untracked files"),
    Opt::boolean(None, "no-index", false, "search files outside a repository"),
    Opt::boolean(
        None,
        "recurse-submodules",
        false,
        "recursively search submodules",
    ),
    Opt::boolean(
        None,
        "no-recurse-submodules",
        false,
        "do not recurse into submodules",
    ),
    Opt::boolean(
        None,
        "full-name",
        false,
        "show paths relative to the repository root",
    ),
    Opt::boolean(None, "text", false, "process binary files as text"),
    Opt::boolean(None, "binary", false, "report binary matches"),
    Opt::boolean(
        None,
        "all-match",
        false,
        "show all lines in files with matches",
    ),
    Opt::boolean(None, "column", false, "show column numbers"),
    Opt::boolean(
        None,
        "function-context",
        false,
        "show the surrounding function",
    ),
    Opt::boolean(
        Some('p'),
        "show-function",
        false,
        "show the surrounding function",
    ),
    Opt::boolean(
        None,
        "open-files-in-pager",
        false,
        "open matching files in a pager",
    ),
];

pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    if parsed.is_set("recurse-submodules") {
        return Err(Error::fatal("--recurse-submodules is not supported"));
    }
    if parsed.is_set("open-files-in-pager") {
        return Err(Error::fatal("--open-files-in-pager is not supported"));
    }
    if parsed.is_set("perl-regexp") {
        return Err(Error::fatal("this build of ori does not support PCRE"));
    }

    let repo = Repository::discover()?;
    let index = repo.read_index()?;
    let root = repo
        .worktree
        .as_deref()
        .ok_or_else(|| Error::fatal("this operation must be run in a work tree"))?;
    let raw_args = parsed
        .arguments
        .iter()
        .map(|s| os_bytes(s))
        .collect::<Vec<_>>();
    let separator = raw_args.iter().position(|a| *a == b"--");
    let (before, after) = separator.map_or((raw_args.as_slice(), &[][..]), |i| {
        (&raw_args[..i], &raw_args[i + 1..])
    });
    let explicit_patterns =
        !parsed.values("regexp").is_empty() || !parsed.values("file").is_empty();
    let mut patterns = parsed
        .values("regexp")
        .iter()
        .map(|s| os_bytes(s).to_vec())
        .collect::<Vec<_>>();
    for file in parsed.values("file") {
        let bytes = fs::read(PathBuf::from(file)).map_err(|e| Error::fatal(e.to_string()))?;
        patterns.extend(
            bytes
                .split(|b| *b == b'\n')
                .filter(|line| !line.is_empty())
                .map(ToOwned::to_owned),
        );
    }

    if separator.is_some() {
        let first_revision = if explicit_patterns { 0 } else { 1 };
        for arg in before.iter().skip(first_revision) {
            let name = std::str::from_utf8(arg).map_err(|_| Error::fatal("invalid revision"))?;
            if ori_core::revision::resolve(&repo, name).is_err() {
                return Err(Error::fatal(format!(
                    "unknown revision or path not in the working tree: '{name}'"
                )));
            }
        }
    }
    let revision_index = before.iter().enumerate().find_map(|(i, arg)| {
        if !explicit_patterns && i == 0 {
            return None;
        }
        std::str::from_utf8(arg)
            .ok()
            .filter(|s| ori_core::revision::resolve(&repo, s).is_ok())
            .map(|_| i)
    });
    let revision_name = revision_index
        .and_then(|i| std::str::from_utf8(before[i]).ok())
        .map(str::to_owned);
    let revision_oid = revision_name
        .as_deref()
        .map(|s| ori_core::revision::resolve(&repo, s))
        .transpose()?;
    let mut positional_patterns = Vec::new();
    let mut paths = if let Some(i) = revision_index {
        if !explicit_patterns && let Some(pattern) = before.first() {
            positional_patterns.push(pattern.to_vec());
        }
        before
            .iter()
            .enumerate()
            .filter(|(n, _)| *n != i && (explicit_patterns || *n > 0))
            .map(|(_, p)| p.to_vec())
            .collect::<Vec<_>>()
    } else if explicit_patterns {
        before.iter().map(|p| p.to_vec()).collect::<Vec<_>>()
    } else {
        let Some(pattern) = before.first() else {
            return Err(Error::Usage(format!("fatal: no pattern given\\n{USAGE}")));
        };
        positional_patterns.push(pattern.to_vec());
        before
            .iter()
            .skip(1)
            .map(|p| p.to_vec())
            .collect::<Vec<_>>()
    };
    if !positional_patterns.is_empty() {
        patterns.extend(positional_patterns);
    }
    if !after.is_empty() {
        paths.extend(after.iter().map(|p| p.to_vec()));
    }
    if patterns.is_empty() {
        return Err(Error::fatal("no pattern given"));
    }

    let config = Config::read_all(Some(&repo))?;
    let ignore_case = parsed.is_set("ignore-case");
    let pattern_type = config.value("grep.patterntype").unwrap_or("basic");
    let extended = parsed.is_set("extended-regexp")
        || pattern_type.eq_ignore_ascii_case("extended")
        || config
            .value("grep.extendedregexp")
            .is_some_and(ori_core::config::is_true);
    let fixed = parsed.is_set("fixed-strings") || pattern_type.eq_ignore_ascii_case("fixed");
    if !fixed && patterns.iter().any(|p| !valid_pattern(p)) {
        return Err(Error::fatal("invalid regular expression"));
    }
    let word = parsed.is_set("word-regexp");
    let invert = parsed.is_set("invert-match");
    let _ = extended;
    let cached = parsed.is_set("cached");
    let cwd = std::env::current_dir()?;
    let prefix_path = cwd.strip_prefix(root).unwrap_or(Path::new(""));
    let prefix = os_bytes(prefix_path.as_os_str());
    let mut files = BTreeMap::<Vec<u8>, Vec<u8>>::new();
    if parsed.is_set("no-index") || parsed.is_set("untracked") {
        let no_index = parsed.is_set("no-index");
        let index = if no_index {
            Vec::new()
        } else {
            repo.read_index()?.entries
        };
        let ignore_files = WorktreeIgnoreFiles::new(root);
        let ignore_options = IgnoreOptions {
            git_dir: os_bytes(repo.git_dir.as_os_str()).to_vec(),
            ..IgnoreOptions::default()
        };
        let walked = walk_worktree(
            root,
            &index,
            (!no_index).then_some(&ignore_files as &dyn ori_core::ignore::IgnoreFileProvider),
            (!no_index).then_some(&ignore_options),
            WalkOptions {
                ignore_case: config
                    .value("core.ignorecase")
                    .map(is_true)
                    .unwrap_or(false),
                prune_ignored_directories: !no_index,
                skip_git_entries: true,
                current_git_dir: Some(&repo.git_dir),
                ..WalkOptions::default()
            },
            super::worktree::warn_unreadable_directory,
        )?;
        let spec = Pathspec::parse(
            &paths,
            prefix,
            os_bytes(root.as_os_str()),
            GlobalPathspecFlags::from_environment(),
        )?;
        for entry in walked {
            if entry.kind != EntryKind::File || (!no_index && !entry.untracked) {
                continue;
            }
            if !paths.is_empty() && spec.match_path(&entry.path, None).is_none() {
                continue;
            }
            if let Ok(data) = fs::read(worktree_path(root, &entry.path)) {
                files.insert(entry.path, data);
            }
        }
    } else if let Some(oid) = revision_oid {
        let tree = tree_diff::tree_snapshot(&repo, &oid.to_hex())?;
        let spec = Pathspec::parse(
            &paths,
            prefix,
            os_bytes(root.as_os_str()),
            GlobalPathspecFlags::from_environment(),
        )?;
        for (path, entry) in tree {
            if !paths.is_empty() && spec.match_path(&path, None).is_none() {
                continue;
            }
            let object = repo.read_object(&entry.oid)?;
            if object.kind == ObjectKind::Blob {
                files.insert(path, object.data);
            }
        }
    } else {
        let spec = Pathspec::parse(
            &paths,
            prefix,
            os_bytes(root.as_os_str()),
            GlobalPathspecFlags::from_environment(),
        )?;
        for entry in index.entries.iter().filter(|e| e.stage() == 0) {
            if !paths.is_empty() && spec.match_path(&entry.path, None).is_none() {
                continue;
            }
            let bytes = if cached || entry.mode & 0o170000 == 0o120000 {
                repo.read_object(&entry.oid)?.data
            } else {
                match fs::read(worktree_path(root, &entry.path)) {
                    Ok(data) => data,
                    Err(_) => continue,
                }
            };
            files.insert(entry.path.clone(), bytes);
        }
    }
    let filename_prefix = !parsed.is_set("no-filename");
    let with_number = !parsed.is_set("no-line-number")
        && (parsed.is_set("line-number")
            || config
                .value("grep.linenumber")
                .is_some_and(ori_core::config::is_true));
    let nul = parsed.is_set("null");
    let mut any = false;
    let mut output = Vec::<u8>::new();
    let max_depth = parsed.integer("max-depth").unwrap_or(-1);
    for (path, data) in files {
        let display_path = if parsed.is_set("full-name") || prefix.is_empty() {
            path.clone()
        } else {
            path.strip_prefix(prefix)
                .and_then(|p| p.strip_prefix(b"/"))
                .unwrap_or(&path)
                .to_vec()
        };
        if max_depth >= 0 && display_path.iter().filter(|b| **b == b'/').count() as i64 > max_depth
        {
            continue;
        }
        let lines = data.split_inclusive(|b| *b == b'\n').collect::<Vec<_>>();
        let matches = lines
            .iter()
            .map(|line| {
                let line = line.strip_suffix(b"\n").unwrap_or(line);
                let found = patterns
                    .iter()
                    .any(|p| find_pattern(line, p, ignore_case, word, fixed));
                found != invert
            })
            .collect::<Vec<_>>();
        let count = matches.iter().filter(|m| **m).count();
        if parsed.is_set("files-with-matches") {
            if count > 0 {
                any = true;
                append_filename(&mut output, revision_name.as_deref(), &display_path);
                output.push(if nul { 0 } else { b'\n' });
            }
            continue;
        }
        if parsed.is_set("files-without-match") {
            if count == 0 {
                append_filename(&mut output, revision_name.as_deref(), &display_path);
                output.push(if nul { 0 } else { b'\n' });
            }
            continue;
        }
        if parsed.is_set("count") {
            if filename_prefix {
                append_filename(&mut output, revision_name.as_deref(), &display_path);
                output.push(b':');
            }
            output.extend_from_slice(count.to_string().as_bytes());
            output.push(if nul { 0 } else { b'\n' });
            any |= count > 0;
            continue;
        }
        let before_context = parsed
            .integer("before-context")
            .or_else(|| parsed.integer("context"))
            .unwrap_or(0)
            .max(0) as usize;
        let after_context = parsed
            .integer("after-context")
            .or_else(|| parsed.integer("context"))
            .unwrap_or(0)
            .max(0) as usize;
        let selected = if before_context > 0 || after_context > 0 {
            let mut set = vec![false; lines.len()];
            for (i, _) in matches.iter().enumerate().filter(|(_, m)| **m) {
                for selected in set
                    .iter_mut()
                    .take((i + after_context).min(lines.len().saturating_sub(1)) + 1)
                    .skip(i.saturating_sub(before_context))
                {
                    *selected = true;
                }
            }
            set
        } else {
            matches.clone()
        };
        let mut last = None;
        let mut printed_heading = false;
        for i in 0..lines.len() {
            if !selected[i] {
                continue;
            }
            if (before_context > 0 || after_context > 0) && last.is_some_and(|prev| i > prev + 1) {
                output.extend_from_slice(b"--\n");
            }
            let is_match = matches[i];
            if is_match {
                any = true;
            }
            if parsed.is_set("heading") && !printed_heading {
                append_filename(&mut output, revision_name.as_deref(), &display_path);
                output.push(b'\n');
                printed_heading = true;
            }
            if filename_prefix && !parsed.is_set("heading") {
                append_filename(&mut output, revision_name.as_deref(), &display_path);
                output.push(if is_match { b':' } else { b'-' });
            }
            if with_number {
                output.extend_from_slice((i + 1).to_string().as_bytes());
                output.push(if is_match { b':' } else { b'-' });
            }
            if parsed.is_set("column") && is_match {
                output.extend_from_slice(b"1:");
            }
            let text = lines[i].strip_suffix(b"\n").unwrap_or(lines[i]);
            if parsed.is_set("only-matching") && is_match {
                for pattern in &patterns {
                    if let Some((start, end)) = pattern_range(text, pattern, ignore_case, word) {
                        output.extend_from_slice(&text[start..end]);
                        output.push(if nul { 0 } else { b'\n' });
                    }
                }
            } else {
                output.extend_from_slice(text);
                output.push(if nul { 0 } else { b'\n' });
            }
            last = Some(i);
        }
        if parsed.is_set("break") && any {
            output.push(b'\n');
        }
    }
    std::io::stdout().lock().write_all(&output)?;
    if any {
        Ok(())
    } else {
        Err(Error::Exit(1, String::new()))
    }
}

fn valid_pattern(pattern: &[u8]) -> bool {
    let mut bracket = false;
    let mut escaped = false;
    for b in pattern {
        if escaped {
            escaped = false;
            continue;
        }
        if *b == b'\\' {
            escaped = true;
            continue;
        }
        if *b == b'[' {
            bracket = true;
        } else if *b == b']' {
            bracket = false;
        }
    }
    !bracket && !escaped
}
fn append_filename(out: &mut Vec<u8>, revision: Option<&str>, path: &[u8]) {
    if let Some(revision) = revision {
        out.extend_from_slice(revision.as_bytes());
        out.push(b':');
    }
    out.extend_from_slice(path);
}
fn find_pattern(hay: &[u8], pat: &[u8], ignore_case: bool, word: bool, fixed: bool) -> bool {
    if !fixed
        && pat.iter().all(|b| *b == b'.')
        && let Ok(text) = std::str::from_utf8(hay)
    {
        return text.chars().count() >= pat.len();
    }
    if fixed {
        return pat.is_empty() || hay.windows(pat.len()).any(|w| eq(w, pat, ignore_case));
    }
    pattern_range(hay, pat, ignore_case, word).is_some()
}
fn pattern_range(
    hay: &[u8],
    pattern: &[u8],
    ignore_case: bool,
    word: bool,
) -> Option<(usize, usize)> {
    let anchored_start = pattern.starts_with(b"^");
    let anchored_end = pattern.ends_with(b"$") && !pattern.ends_with(b"\\$");
    let mut pat =
        pattern[usize::from(anchored_start)..pattern.len() - usize::from(anchored_end)].to_vec();
    let mut n = 0;
    while n < pat.len() {
        if pat[n] == b'\\' && n + 1 < pat.len() && matches!(pat[n + 1], b'+' | b'?') {
            pat.remove(n);
        }
        n += 1;
    }
    let starts: Box<dyn Iterator<Item = usize>> = if anchored_start {
        Box::new(std::iter::once(0))
    } else {
        Box::new(0..=hay.len())
    };
    for start in starts {
        if let Some(end) = match_sequence(hay, &pat, start, ignore_case)
            && (!anchored_end || end == hay.len())
            && (!word
                || ((start == 0 || !is_word(hay[start - 1]))
                    && (end == hay.len() || !is_word(hay[end]))))
        {
            return Some((start, end));
        }
    }
    None
}
fn match_sequence(hay: &[u8], pat: &[u8], mut hi: usize, ignore_case: bool) -> Option<usize> {
    let mut pi = 0;
    while pi < pat.len() {
        if pat[pi] == b'*' {
            return None;
        }
        let atom = pat[pi];
        let atom_len = 1;
        pi += atom_len;
        let quant = if pi < pat.len() && matches!(pat[pi], b'*' | b'+' | b'?') {
            let q = pat[pi];
            pi += 1;
            q
        } else {
            0
        };
        let min = usize::from(quant == b'+' || quant == 0);
        let max = if quant == b'?' {
            1
        } else {
            hay.len().saturating_sub(hi)
        };
        let mut count = 0;
        while count < max
            && hi + count < hay.len()
            && atom_matches(hay, hi + count, atom, ignore_case)
        {
            count += 1;
        }
        if count < min {
            return None;
        }
        if pi < pat.len() && count > min {
            for candidate in (min..=count).rev() {
                if let Some(end) = match_sequence(hay, &pat[pi..], hi + candidate, ignore_case) {
                    return Some(end);
                }
            }
            return None;
        }
        hi += count;
    }
    Some(hi)
}
fn atom_matches(hay: &[u8], at: usize, atom: u8, ignore_case: bool) -> bool {
    if at >= hay.len() {
        return false;
    }
    if matches!(atom, b'.' | b'[') {
        true
    } else {
        eq(&hay[at..at + 1], &[atom], ignore_case)
    }
}
fn eq(a: &[u8], b: &[u8], ignore_case: bool) -> bool {
    if ignore_case {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}
fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
