//! `diff-tree --stdin` multiplexes object requests and literal lines. Use one
//! store and renderer for the stream, flushing each record independently.
use super::{Batches, Command, Options, Output, Queue, Render, gitlinks, top_level};
use crate::{Context, ExitStatus, output_error, revision, stage};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_diff::tree_to_tree_with_limit;
use fori_history::Commit;
use std::ffi::OsString;
use std::io::{self, BufRead, Read};
use std::os::unix::ffi::OsStrExt;

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut always = false;
    let mut flags = Vec::new();
    let mut paths = false;
    let mut subject = false;
    let mut suppress = false;
    for arg in args {
        if paths {
            flags.push(arg.clone());
            continue;
        }
        match arg.as_bytes() {
            b"--format=%s" | b"--format=tformat:%s" => subject = true,
            b"-s" | b"--no-patch" => suppress = true,
            b"--" => {
                paths = true;
                flags.push(arg.clone());
            }
            path if !path.starts_with(b"-") && ctx.cwd.join(arg).exists() => {
                paths = true;
                flags.push("--".into());
                flags.push(arg.clone());
            }
            b"--stdin" => (),
            b"--always" => always = true,
            b"-p" | b"--patch" | b"--patch-with-raw" | b"--full-index" | b"-r" | b"-z" | b"--root" | b"--raw"
            | b"--no-commit-id" | b"--name-only" | b"--name-status" | b"--abbrev" | b"--no-abbrev" | b"--quiet"
            | b"--exit-code" => flags.push(arg.clone()),
            value if value.starts_with(b"--abbrev=") => flags.push(arg.clone()),
            _ => return Err(Error::unsupported("diff-tree --stdin option, revision or pathspec")),
        }
    }
    if suppress && !subject
        || subject && (always || flags.iter().take_while(|a| *a != "--").any(|a| a == "-z" || a == "--no-commit-id"))
    {
        return Err(Error::unsupported("diff-tree --stdin heading options"));
    }
    match ctx.repo.layout.format {
        Format::Sha1 => render::<Sha1>(ctx, &flags, always, subject, suppress),
        Format::Sha256 => render::<Sha256>(ctx, &flags, always, subject, suppress),
    }
}

fn render<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    always: bool,
    subject: bool,
    suppress: bool,
) -> Result<ExitStatus> {
    let (mut opts, _, paths) = Options::parse(ctx, args, Command::Tree)?;
    if subject {
        if opts.patch {
            return Err(Error::unsupported("diff-tree --stdin formatted patch headings"));
        }
        opts.no_id = true;
        if suppress {
            opts.names = super::options::Names::None;
        }
    }
    let store = ctx.objects::<H>()?;
    let high = ctx.repo.config.boolean("core.quotepath", true)?;
    let mut output = Output {
        store: &store,
        opts: &opts,
        paths: &paths,
        batches: Batches::new(&store, opts.width(), high),
        links: Some(gitlinks::Links::new(&ctx.repo, &ctx.overrides, Command::Tree)),
        queue: Queue::default(),
        render: Render::default(),
        out: ctx.out,
        header: None,
        changed: false,
    };
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    let mut raw = Vec::new();
    loop {
        line.clear();
        // builtin/diff-tree.c uses fgets with a 1000-byte buffer.
        if (&mut input)
            .take(999)
            .read_until(b'\n', &mut line)
            .map_err(|e| Error::io("read diff-tree requests", "stdin", e))?
            == 0
        {
            break;
        }
        let Some((id, rest)) = request::<H>(&line) else {
            output.out.write_all(&line).and_then(|()| output.out.flush()).map_err(output_error)?;
            continue;
        };
        let Some(rest) = rest.strip_suffix(b"\n") else { continue };
        let kind = match store.read(&id, &mut raw) {
            Ok(kind) => kind,
            Err(err) if matches!(err.reason(), fori_core::Reason::Missing(_)) => continue,
            Err(err) => return Err(err),
        };
        let (before, after) = match kind {
            ObjectKind::Commit => {
                let commit = Commit::<H>::parse(&raw)?;
                let (first, merge) = if let Some((fake, tail)) = parent::<H>(rest) {
                    (Some(fake), parent::<H>(tail).is_some())
                } else {
                    let mut actual = commit.parents();
                    (actual.next(), actual.next().is_some())
                };
                if merge || first.is_none() && !opts.root {
                    if always {
                        heading(&mut output, id)?;
                    }
                    continue;
                }
                output.header = (!opts.no_id).then_some(id);
                if subject {
                    // The first surviving path flushes the heading. If no path
                    // survives, discard it before processing another request.
                    crate::pretty::commit_subject(commit.message(), &mut output.render.raw);
                    output.render.raw.extend_from_slice(if suppress { b"\n" } else { b"\n\n" });
                }
                let tree = commit.tree;
                (first.map(|p| revision::tree(&store, p, &mut raw)).transpose()?, tree)
            }
            ObjectKind::Tree => {
                let Some((right, [])) = parent::<H>(rest) else {
                    eprintln!("error: Need exactly two trees, separated by a space");
                    continue;
                };
                match store.header(&right) {
                    Ok((ObjectKind::Tree, _)) => (),
                    Ok(_) => continue,
                    Err(e) if matches!(e.reason(), fori_core::Reason::Missing(_)) => continue,
                    Err(e) => return Err(e),
                }
                writeln!(output.out, "{id} {right}").map_err(output_error)?;
                output.header = None;
                (Some(id), right)
            }
            _ => {
                eprintln!("error: Object {id} is a {}, not a commit or tree", kind.name());
                continue;
            }
        };
        if opts.recursive {
            tree_to_tree_with_limit(&stage::Store(&store), before, Some(after), opts.max_depth, |c| output.push(c))?;
        } else {
            top_level(&store, before, Some(after), |c| output.push(c))?;
        }
        output.flush()?;
        output.render.raw.clear();
        if always && kind == ObjectKind::Commit && (opts.no_id || output.header.is_some()) {
            heading(&mut output, id)?;
        }
        output.out.flush().map_err(output_error)?;
    }
    Ok(if opts.exit && output.changed { ExitStatus::Failure } else { ExitStatus::Success })
}
fn heading<H: HashKind>(output: &mut Output<'_, H>, id: Id<H>) -> Result<()> {
    output
        .out
        .write_all(id.hex().as_bytes())
        .and_then(|()| output.out.write_all(&[output.opts.term()]))
        .map_err(output_error)
}
fn request<H: HashKind>(bytes: &[u8]) -> Option<(Id<H>, &[u8])> {
    let (hex, tail) = bytes.split_at_checked(2 * H::LEN)?;
    Some((Id::from_hex(hex)?, tail))
}
fn parent<H: HashKind>(bytes: &[u8]) -> Option<(Id<H>, &[u8])> {
    let (space, rest) = bytes.split_first()?;
    if !space.is_ascii_whitespace() {
        return None;
    }
    request(rest)
}
