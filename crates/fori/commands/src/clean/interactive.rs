//! Choose only among entries of the preflighted removal plan. Directory
//! selections include planned descendants, never a fresh recursive walk.
use super::{Context, Error, Result, output_error};
use std::{
    collections::HashSet,
    ffi::OsStr,
    io::{self, BufRead, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};

type Picks = HashSet<Vec<u8>>;
pub(super) fn contains(set: &Picks, name: &[u8]) -> bool {
    set.contains(name)
        || name.iter().enumerate().any(|(n, b)| *b == b'/' && name.get(..n).is_some_and(|parent| set.contains(parent)))
}

struct Item<'a> {
    path: &'a [u8],
    display: Vec<u8>,
    quoted: Vec<u8>,
}

fn prompt(out: &mut dyn Write, text: &[u8]) -> Result<Option<Vec<u8>>> {
    out.write_all(text).and_then(|()| out.flush()).map_err(output_error)?;
    let mut answer = Vec::new();
    let size = io::stdin()
        .lock()
        .take(65537)
        .read_until(b'\n', &mut answer)
        .map_err(|e| Error::io("read choice", "stdin", e))?;
    if size > 65536 {
        return Err(Error::invalid("choice too long"));
    }
    if size == 0 {
        return Ok(None);
    }
    if answer.last() == Some(&b'\n') {
        answer.pop();
    }
    Ok(Some(answer))
}

fn columns(out: &mut dyn Write, mode: crate::column::Mode, lines: Vec<Vec<u8>>) -> Result<()> {
    let mut buf = Vec::new();
    mode.print(&lines, &mut buf, 2)?;
    for row in buf.split_inclusive(|&b| b == b'\n') {
        out.write_all(b"  ").and_then(|()| out.write_all(row)).map_err(output_error)?;
    }
    Ok(())
}

const COMMANDS: [&[u8]; 6] = [b"clean", b"filter by pattern", b"select by numbers", b"ask each", b"quit", b"help"];
fn numbered(n: usize, picked: bool, name: &[u8]) -> Vec<u8> {
    let mut text = format!("{}{:2}: ", if picked { '*' } else { ' ' }, n + 1).into_bytes();
    text.extend_from_slice(name);
    text
}

pub(super) fn choose(ctx: &mut Context<'_>, root: &Path, reports: &[(&[u8], bool)], quote: bool) -> Result<Picks> {
    let files = crate::column::Mode::listing(&ctx.repo.config, b"clean", Some(b"always"))?.unwrap_or_default();
    let menu =
        crate::column::Mode::listing(&ctx.repo.config, b"clean", Some(b"always,row,nodense"))?.unwrap_or_default();
    let mut items = Vec::new();
    let mut directories = Picks::new();
    for &(path, directory) in reports {
        if contains(&directories, path) {
            continue;
        }
        let mut display = crate::rev_parse::relative(&ctx.cwd, &root.join(OsStr::from_bytes(path)));
        if directory {
            directories.insert(path.to_vec());
            display.push(b'/');
        }
        let mut quoted = Vec::new();
        fori_diff::quote_path(&mut quoted, &display, quote);
        items.push(Item { path, display, quoted });
    }
    while !items.is_empty() {
        ctx.line(if items.len() == 1 {
            b"Would remove the following item:"
        } else {
            b"Would remove the following items:"
        })?;
        columns(ctx.out, files, items.iter().map(|item| item.quoted.clone()).collect())?;
        let action = loop {
            ctx.line(b"*** Commands ***")?;
            columns(ctx.out, menu, COMMANDS.iter().enumerate().map(|(n, name)| numbered(n, false, name)).collect())?;
            let Some(answer) = prompt(ctx.out, b"What now> ")? else { break 4 };
            let answer = answer.trim_ascii();
            if answer.is_empty() {
                continue;
            }
            if let Some(index) = COMMANDS
                .iter()
                .enumerate()
                .position(|(n, s)| s.starts_with(answer) || answer == (n + 1).to_string().as_bytes())
            {
                break index;
            }
            ctx.line(&[b"Huh (".as_slice(), answer, b")?"].concat())?;
        };
        match action {
            0=>break,
            1=>filter(ctx,files,&mut items)?,
            2=>select(ctx,menu,&mut items)?,
            3=>{
                let mut picks=Picks::new();
                for item in items {
                    let question=[b"Remove ".as_slice(),&item.quoted,b" [y/N]? "].concat();
                    let Some(answer)=prompt(ctx.out,&question)? else {ctx.line(b"")?;break};
                    if !answer.is_empty() && b"yes".starts_with(&answer.to_ascii_lowercase()){picks.insert(item.path.to_vec());}
                }
                return Ok(picks);
            }
            4=>{ctx.line(b"Bye.")?; return Ok(Picks::new());}
            _=>ctx.line(b"clean               - start cleaning\nfilter by pattern   - exclude items from deletion\nselect by numbers   - select items to be deleted by numbers\nask each            - confirm each deletion (like \"rm -i\")\nquit                - stop cleaning\nhelp                - this screen\n?                   - help for prompt selection")?,
        }
        if items.is_empty() {
            ctx.line(b"No more files to clean, exiting.")?;
        }
    }
    Ok(items.into_iter().map(|item| item.path.to_vec()).collect())
}

fn filter(ctx: &mut Context<'_>, mode: crate::column::Mode, items: &mut Vec<Item<'_>>) -> Result<()> {
    let fold = ctx.repo.config.boolean("core.ignorecase", false)?;
    let mut changed = true;
    while !items.is_empty() {
        if changed {
            columns(ctx.out, mode, items.iter().map(|item| item.quoted.clone()).collect())?;
        }
        let Some(answer) = prompt(ctx.out, b"Input ignore patterns>> ")? else {
            ctx.line(b"")?;
            break;
        };
        if answer.is_empty() {
            break;
        }
        let patterns: Vec<_> = answer
            .split(|&b| b == b' ')
            .filter(|s| !s.is_empty())
            .map(|s| {
                let pat = s.strip_prefix(b"!").unwrap_or(s);
                let name = pat.strip_suffix(b"/").unwrap_or(pat);
                (
                    fori_repo::Pattern::new(name, true, fold),
                    s.starts_with(b"!"),
                    name.contains(&b'/'),
                    pat.ends_with(b"/"),
                )
            })
            .collect();
        let old = items.len();
        items.retain(|item| {
            let dir = item.display.ends_with(b"/");
            let path = item.display.strip_suffix(b"/").unwrap_or(&item.display);
            patterns
                .iter()
                .rev()
                .find(|(p, _, full, only_dir)| {
                    (!only_dir || dir)
                        && if *full { p.matches(path) } else { path.split(|&b| b == b'/').any(|part| p.matches(part)) }
                })
                .is_none_or(|(_, negative, _, _)| *negative)
        });
        changed = old != items.len();
        if !changed {
            ctx.line(&[b"WARNING: Cannot find items matched by: ".as_slice(), &answer].concat())?;
        }
    }
    Ok(())
}

fn number(s: &[u8]) -> Option<usize> {
    std::str::from_utf8(s).ok()?.parse().ok()
}
fn range(token: &[u8], items: &[Item<'_>]) -> Option<std::ops::Range<usize>> {
    if token == b"*" {
        return Some(0..items.len());
    }
    let mut parts = token.splitn(2, |&b| b == b'-');
    if let Some(start) = number(parts.next()?) {
        let end = match parts.next() {
            None => start,
            Some(b"") => items.len(),
            Some(s) => number(s)?,
        };
        return (start > 0 && start <= end && end <= items.len()).then(|| start - 1..end);
    }
    let mut matches = items.iter().enumerate().filter(|(_, item)| item.display.starts_with(token));
    let (n, _) = matches.next()?;
    matches.next().is_none().then_some(n..n + 1)
}
fn select(ctx: &mut Context<'_>, menu: crate::column::Mode, items: &mut Vec<Item<'_>>) -> Result<()> {
    let mut picked = vec![false; items.len()];
    loop {
        columns(
            ctx.out,
            menu,
            items.iter().zip(&picked).enumerate().map(|(n, (item, &yes))| numbered(n, yes, &item.display)).collect(),
        )?;
        let Some(answer) = prompt(ctx.out, b"Select items to delete>> ")? else {
            items.clear();
            return Ok(());
        };
        if answer.is_empty() {
            break;
        }
        for word in answer.split(|&b| b == b',' || b == b' ').filter(|s| !s.is_empty()) {
            let token = word.strip_prefix(b"-").unwrap_or(word);
            if !token.is_empty()
                && let Some(flags) = range(token, items).and_then(|r| picked.get_mut(r))
            {
                flags.fill(token == word);
            } else {
                ctx.line(&[b"Huh (".as_slice(), word, b")?"].concat())?;
            }
        }
    }
    let mut choices = picked.into_iter();
    items.retain(|_| choices.next().unwrap_or(false));
    Ok(())
}
