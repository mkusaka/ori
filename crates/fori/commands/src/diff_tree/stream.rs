//! `diff-tree --stdin` multiplexes object requests and literal lines. Use one
//! store and renderer for the stream, flushing each record independently.
use super::{AttrWalk, Batches, Command, DisplayTrees, Header, Options, Output, Queue, Render, gitlinks, top_level};
use crate::{Context, ExitStatus, output_error, revision};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Result, Sha1, Sha256};
use fori_history::Commit;
use std::ffi::OsString;
use std::io::{self, BufRead, Read};
use std::os::unix::ffi::OsStrExt;

pub(super) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let mut always = false;
    let mut flags = Vec::new();
    let mut paths = false;
    let mut subject = false;
    let mut quick = false;
    for arg in args {
        if paths {
            flags.push(arg.clone());
            continue;
        }
        match arg.as_bytes() {
            b"--format=%s" | b"--format=tformat:%s" => subject = true,
            b"--quiet" => {
                quick = true;
                flags.push(arg.clone());
            }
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
            [b'-', b'S' | b'G' | b'l' | b'M' | b'C' | b'B', ..] => flags.push(arg.clone()),
            value => {
                // arguments() already joined detached values. Leave validation to
                // Options, but admit only modes supported by the stream walker.
                let key = value.split(|&b| b == b'=').next().unwrap_or_default();
                match key {
                    b"-p" | b"--patch" | b"--patch-with-raw" | b"--full-index" | b"-r" | b"-t" | b"-z" | b"--root"
                    | b"--raw" | b"--no-commit-id" | b"--name-only" | b"--name-status" | b"--abbrev"
                    | b"--no-abbrev" | b"--exit-code" | b"-s" | b"--no-patch" | b"-R" | b"--no-full-index"
                    | b"--line-prefix" | b"--src-prefix" | b"--dst-prefix" | b"--no-prefix" | b"--default-prefix" => (),
                    b"--stat"
                    | b"--shortstat"
                    | b"--numstat"
                    | b"--summary"
                    | b"--compact-summary"
                    | b"--dirstat"
                    | b"--patch-with-stat"
                    | b"--stat-count"
                    | b"--stat-width"
                    | b"--stat-name-width"
                    | b"--stat-graph-width" => (),
                    b"--no-renames"
                    | b"--find-renames"
                    | b"--find-copies"
                    | b"--break-rewrites"
                    | b"--find-copies-harder"
                    | b"--no-find-copies-harder"
                    | b"--rename-empty"
                    | b"--no-rename-empty"
                    | b"--pickaxe-all"
                    | b"--pickaxe-regex"
                    | b"--diff-filter"
                    | b"--find-object" => (),
                    _ => return Err(Error::unsupported("diff-tree --stdin option, revision or pathspec")),
                }
                flags.push(arg.clone());
            }
        }
    }
    match ctx.repo.layout.format {
        Format::Sha1 => render::<Sha1>(ctx, &flags, always, subject, quick),
        Format::Sha256 => render::<Sha256>(ctx, &flags, always, subject, quick),
    }
}

fn render<H: HashKind>(
    ctx: &mut Context<'_>,
    args: &[OsString],
    always: bool,
    subject: bool,
    quick: bool,
) -> Result<ExitStatus> {
    let (mut opts, revs, paths) = Options::parse(ctx, args, Command::Tree)?;
    if !revs.is_empty() {
        return Err(Error::unsupported("diff-tree --stdin revision"));
    }
    opts.record_prefix = !opts.line_prefix.is_empty();
    let limit = opts.walk_limit.insert(Default::default()).clone();
    let store = ctx.objects::<H>()?;
    let trees = DisplayTrees::<_, false> { store: &store, visit_equal: paths.has_object_mode() };
    let snapshot;
    let mut source = if paths.needs_attributes() {
        snapshot = crate::ls_files::snapshot::<H>(&ctx.repo)?;
        Some(crate::check_attr::PathAttributes::new(&ctx.repo, &ctx.overrides, &snapshot.index, |id, buf| {
            store.read(id, buf).map(drop)
        })?)
    } else {
        None
    };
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
                output.header = Some(if subject {
                    let mut bytes = Vec::new();
                    crate::pretty::commit_subject(commit.message(), &mut bytes);
                    Header::Subject(bytes)
                } else {
                    Header::Id(id)
                });
                if merge || first.is_none() && !opts.root {
                    if always {
                        output.heading(false)?;
                        output.out.flush().map_err(output_error)?;
                    }
                    continue;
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
        // tree-diff.c checks the previous quick result before visiting entries.
        // Each actual diffcore flush then replaces the exit status.
        let skip = quick && !opts.statuses.active() && output.changed;
        output.changed = false;
        if !skip {
            let emit = |c: fori_diff::Change<'_, H>| output.tree_entry(c, AttrWalk::DiffTree, source.as_mut());
            if opts.recursive {
                opts.walk(&trees, before, Some(after), emit)?;
            } else {
                top_level(&store, before, Some(after), opts.top_sources(), emit)?;
            }
            output.unchanged(before, Some(after), AttrWalk::DiffTree, source.as_mut())?;
            output.flush()?;
            output.render.next_request();
        }
        if always {
            output.heading(false)?;
        }
        output.out.flush().map_err(output_error)?;
    }
    super::warn_limit("diff.renameLimit", limit.take());
    Ok(if opts.exit && output.changed { ExitStatus::Failure } else { ExitStatus::Success })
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
