use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use super::options::{DeclarativeOption as Opt, ParsedArgs};
use ori_core::config::write_lockfile;
use ori_core::{Error, Result};

pub(super) const USAGE: &str =
    "usage: git mailsplit [-b] [-d<prec>] [-f<nn>] [-q] -o<directory> [--] <mbox>";
pub(super) const OPTIONS: &[Opt] = &[
    Opt::boolean(Some('h'), "help", false, "show the help").hidden(),
    Opt::boolean(
        Some('b'),
        "keep-bom",
        false,
        "don't split mails with a header BOM",
    ),
    Opt::boolean(
        Some('q'),
        "quiet",
        false,
        "don't print the number of messages",
    ),
    Opt::string(
        Some('o'),
        "output-directory",
        "dir",
        false,
        "directory to store the split messages",
    ),
    Opt::integer(
        Some('d'),
        "number-width",
        "n",
        false,
        "number of digits in output filenames",
    ),
    Opt::integer(
        Some('f'),
        "start-number",
        "n",
        false,
        "start numbering at <n>",
    ),
    Opt::boolean(None, "keep-cr", false, "don't strip CR from lines"),
];
pub fn run(parsed: ParsedArgs) -> Result<()> {
    if parsed.is_set("help") {
        return Err(Error::UsageHelp(format!("{USAGE}\n")));
    }
    let mut input = Vec::new();
    if let Some(source) = parsed.arguments.first() {
        if source == "-" {
            io::stdin().read_to_end(&mut input)?;
        } else {
            input = fs::read(source)?;
        }
    } else {
        io::stdin().read_to_end(&mut input)?;
    }
    let mut messages = Vec::<Vec<u8>>::new();
    let mut current = Vec::new();
    for line in input.split_inclusive(|b| *b == b'\n') {
        if line.starts_with(b"From ") && line.contains(&b'\n') {
            if !current.is_empty() {
                messages.push(std::mem::take(&mut current));
            }
        } else {
            current.extend_from_slice(line);
        }
    }
    if !current.is_empty() {
        messages.push(current);
    }
    let out = parsed
        .value("output-directory")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    fs::create_dir_all(&out)?;
    let width = parsed.integer("number-width").unwrap_or(4).clamp(1, 9) as usize;
    let first = parsed.integer("start-number").unwrap_or(1).max(0) as usize;
    for (i, mut message) in messages.into_iter().enumerate() {
        if !parsed.is_set("keep-cr") {
            message = message
                .split(|b| *b == b'\n')
                .enumerate()
                .flat_map(|(n, line)| {
                    let line = line.strip_suffix(b"\r").unwrap_or(line);
                    let mut v = line.to_vec();
                    if n > 0 {
                        v.push(b'\n');
                    }
                    v
                })
                .collect();
        }
        let path = out.join(format!("{:0width$}", first + i, width = width));
        write_lockfile(Path::new(&path), &message)?;
    }
    if !parsed.is_set("quiet") {
        println!("{}", count_mail(&input));
    }
    Ok(())
}
fn count_mail(input: &[u8]) -> usize {
    let starts = input
        .split_inclusive(|b| *b == b'\n')
        .filter(|l| l.starts_with(b"From "))
        .count();
    if starts == 0 {
        usize::from(!input.is_empty())
    } else {
        starts
    }
}
