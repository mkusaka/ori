use crate::{
    Context, ExitStatus, diff_tree::LogDiff, for_each_ref::object::date_value, output_error, pretty::Person, ranges,
    revision,
};
use fori_core::{Error, Format, HashKind, Result, Sha1, Sha256};
use fori_history::{Commit, Need, Options, Page};
use std::{ffi::OsString, io::Write, os::unix::ffi::OsStrExt};

struct Mail<'a> {
    stdout: bool,
    quiet: bool,
    root: bool,
    number: Option<bool>,
    prefix: &'a [u8],
    signature: &'a [u8],
    limit: Option<usize>,
    stat: bool,
    keep: bool,
    zero: bool,
    dir: Option<&'a [u8]>,
    diff: Vec<OsString>,
    revs: Vec<&'a [u8]>,
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut opts = Mail {
        stdout: false,
        quiet: false,
        root: false,
        number: None,
        prefix: b"PATCH",
        signature: b"2.98.0",
        limit: None,
        stat: true,
        keep: false,
        zero: false,
        dir: None,
        diff: vec!["-p".into(), "--no-color".into()],
        revs: Vec::new(),
    };
    if ctx.repo.config.entries().any(|(_, key, _)| key.starts_with(b"format.")) {
        return Err(Error::unsupported("format-patch configuration"));
    }
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        match arg.as_bytes() {
            b"--stdout" => opts.stdout = true,
            b"-q" | b"--quiet" => opts.quiet = true,
            b"--root" => opts.root = true,
            b"--zero-commit" => opts.zero = true,
            b"--numbered" | b"-n" => opts.number = Some(true),
            b"--no-numbered" | b"-N" => opts.number = Some(false),
            b"-k" | b"--keep-subject" => opts.keep = true,
            b"--no-signature" => opts.signature = b"",
            b"--no-stat" | b"-p" | b"--patch" => opts.stat = false,
            b"--stat" => opts.stat = true,
            b"--no-renames" | b"--full-index" | b"-M" | b"--no-color" => opts.diff.push(arg.clone()),
            b"-o" | b"--output-directory" => {
                opts.dir = Some(iter.next().ok_or_else(|| Error::invalid("missing output directory"))?.as_bytes())
            }
            v if let Some(name) = v.strip_prefix(b"--output-directory=") => opts.dir = Some(name),
            v if let Some(prefix) = v.strip_prefix(b"--subject-prefix=") => opts.prefix = prefix,
            v if let Some(sig) = v.strip_prefix(b"--signature=") => opts.signature = sig,
            v if let Some(n) = v.strip_prefix(b"--max-count=") => opts.limit = Some(revision::number(n)?),
            [b'-', n @ ..] if !n.is_empty() && n.iter().all(u8::is_ascii_digit) => {
                opts.limit = Some(revision::number(n)?)
            }
            b"--" if iter.len() == 0 => break,
            [b'-', ..] => return Err(Error::unsupported("format-patch option")),
            v => opts.revs.push(v),
        }
    }
    if opts.stdout && opts.dir.is_some() || opts.keep && opts.number == Some(true) {
        return Ok(ExitStatus::Usage);
    }
    if opts.stat {
        opts.diff.push("--stat".into());
    }
    match ctx.repo.layout.format {
        Format::Sha1 => series::<Sha1>(ctx, &opts),
        Format::Sha256 => series::<Sha256>(ctx, &opts),
    }
}
fn series<H: HashKind>(ctx: &mut Context<'_>, opts: &Mail<'_>) -> Result<ExitStatus> {
    let store = ctx.objects::<H>()?;
    let mut history = ranges::history(ctx, &store)?;
    let mut range = ranges::Range::default();
    for &rev in &opts.revs {
        range.add(ctx, &store, &mut history, rev)?;
    }
    if !range.left.is_empty() {
        return Err(Error::unsupported("symmetric patch series"));
    }
    if range.tips.is_empty() {
        range.tips.push(ranges::commit(ctx, &store, b"HEAD")?);
    }
    if !opts.root && opts.limit.is_none() && range.negative.is_empty() && range.tips.len() == 1 {
        range.negative.append(&mut range.tips);
        range.tips.push(ranges::commit(ctx, &store, b"HEAD")?);
    }
    let minimum = revision::minimum(&ctx.repo.config, &store)?;
    let diff = LogDiff::parse(ctx, &opts.diff)?;
    let diff = if opts.stat { diff.with_merge_summary() } else { diff };
    let mut walk_opts = Options { max_count: opts.limit, ..Default::default() };
    walk_opts.parents.max = Some(1);
    let mut walk = history.excluding(&range.tips, &range.negative, walk_opts)?;
    let mut page = Page::default();
    let mut scratch = Vec::new();
    let mut series = Vec::new();
    // Resolve every diff and encoding before exposing a numbered series.
    while walk.read_page(Need::Bodies, 128, &mut page)? {
        for (id, raw) in page.bodies() {
            let commit = Commit::<H>::parse(raw)?;
            if commit.encoding().is_some_and(|v| !v.eq_ignore_ascii_case(b"utf-8")) {
                return Err(Error::unsupported("patch encoding"));
            }
            let parent = commit.parents().next().map(|p| revision::tree(&store, p, &mut scratch)).transpose()?;
            let mut patch = Vec::new();
            diff.render(&store, minimum, parent, commit.tree, &mut patch)?;
            if patch.is_empty() {
                continue;
            }
            if patch.split(|&c| c == b'\n').any(|line| line.starts_with(b"Binary files ")) {
                return Err(Error::unsupported("binary patch generation"));
            }
            let person = Person::parse(raw, b"author ");
            let mut header = Vec::new();
            header.extend_from_slice(b"From ");
            if opts.zero {
                header.extend(std::iter::repeat_n(b'0', H::LEN * 2));
            } else {
                header.extend_from_slice(id.hex().as_bytes());
            }
            header.extend_from_slice(b" Mon Sep 17 00:00:00 2001\nFrom: ");
            if !person.name.is_ascii() || person.name.iter().any(|c| b",<>@;:\\\"()[]".contains(c)) {
                return Err(Error::unsupported("quoted mail author"));
            }
            header.extend_from_slice(person.name);
            header.extend_from_slice(b" <");
            header.extend_from_slice(person.email);
            header.extend_from_slice(b">\nDate: ");
            date_value(person.date, b"rfc", &mut header)?;
            let msg = commit.message().trim_ascii_start();
            let (title, body) = if let Some(i) = msg.windows(2).position(|s| s == b"\n\n") {
                let (t, b) = msg.split_at(i);
                (t, b.strip_prefix(b"\n\n").unwrap_or_default())
            } else {
                (msg.trim_ascii_end(), b"".as_slice())
            };
            let title = title.split(|&c| c == b'\n').map(<[u8]>::trim_ascii_end).collect::<Vec<_>>().join(&b' ');
            if !title.is_ascii() || title.len() > 65 || !body.is_ascii() {
                return Err(Error::unsupported("encoded or folded mail"));
            }
            let mut content = body.to_vec();
            if !content.is_empty() && !content.ends_with(b"\n") {
                content.push(b'\n');
            }
            if opts.stat {
                content.extend_from_slice(b"---\n");
            } else if !content.is_empty() {
                content.push(b'\n');
            }
            content.extend_from_slice(&patch);
            if !opts.signature.is_empty() {
                content.extend_from_slice(b"-- \n");
                content.extend_from_slice(opts.signature);
                if !content.ends_with(b"\n") {
                    content.push(b'\n');
                }
                content.push(b'\n');
            }
            series.push((header, title, content));
        }
    }
    let count = series.len();
    let digits = count.to_string().len();
    let numbered = opts.number.unwrap_or(count > 1) && !opts.keep;
    let directory = if let Some(name) = opts.dir {
        let path = ctx.cwd.join(std::ffi::OsStr::from_bytes(name));
        if !path.is_dir() {
            std::fs::create_dir(&path).map_err(|e| Error::io("create output directory", &path, e))?;
        }
        path
    } else {
        ctx.cwd.clone()
    };
    for (index, (mut header, title, content)) in series.into_iter().rev().enumerate() {
        let n = index + 1;
        header.extend_from_slice(b"\nSubject: ");
        if !opts.keep {
            header.push(b'[');
            header.extend_from_slice(opts.prefix);
            if numbered {
                write!(header, " {n:0digits$}/{count}").map_err(output_error)?;
            }
            header.extend_from_slice(b"] ");
        }
        header.extend_from_slice(&title);
        header.extend_from_slice(b"\n\n");
        if opts.stdout {
            if index != 0 {
                ctx.out.write_all(b"\n").map_err(output_error)?;
            }
            ctx.out.write_all(&header).and_then(|_| ctx.out.write_all(&content)).map_err(output_error)?;
        } else {
            let mut name = format!("{n:04}-").into_bytes();
            let mut gap = false;
            for b in title {
                if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.') {
                    if gap && !name.ends_with(b"-") {
                        name.push(b'-');
                    }
                    gap = false;
                    name.push(b);
                } else {
                    gap = true;
                }
            }
            name.truncate(58);
            while name.ends_with(b"-") || name.ends_with(b".") {
                name.pop();
            }
            name.extend_from_slice(b".patch");
            let path = directory.join(std::ffi::OsStr::from_bytes(&name));
            let mut file = std::fs::File::create(&path).map_err(|e| Error::io("create patch", &path, e))?;
            file.write_all(&header)
                .and_then(|_| file.write_all(&content))
                .map_err(|e| Error::io("write patch", &path, e))?;
            if !opts.quiet {
                if let Some(dir) = opts.dir {
                    ctx.out.write_all(dir).map_err(output_error)?;
                    if !dir.ends_with(b"/") {
                        ctx.out.write_all(b"/").map_err(output_error)?;
                    }
                }
                ctx.line(&name)?;
            }
        }
    }
    Ok(ExitStatus::Success)
}
