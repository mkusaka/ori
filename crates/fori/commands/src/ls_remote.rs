use crate::transfer::source::Peer;
use crate::{
    Context, ExitStatus, output_error,
    transfer::{self, config::fetch_remote, transport_error},
};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_repo::{Config, Layout, Pattern};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    ops::Range,
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[derive(Default)]
struct Options {
    branches: bool,
    tags: bool,
    refs: bool,
    symref: bool,
    format: bool,
    get_url: bool,
    quiet: bool,
    exit_code: bool,
    sorted: bool,
    descending: bool,
    version: bool,
    patterns: Vec<Pattern>,
}

impl Options {
    fn matches(&self, path: &[u8]) -> bool {
        let Some(name) = path.strip_prefix(b"/") else { return false };
        if self.refs && (!name.starts_with(b"refs/") || name.ends_with(b"^{}")) {
            return false;
        }
        if (self.branches || self.tags)
            && !(self.branches && name.starts_with(b"refs/heads/") || self.tags && name.starts_with(b"refs/tags/"))
        {
            return false;
        }
        self.patterns.is_empty() || self.patterns.iter().any(|pattern| pattern.matches(path))
    }
}

// Git versioncmp.c: integer runs compare by length before digits. Runs
// starting in zero are fractional, with additional leading zeros first.
pub(crate) fn version_order(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let common = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let (prefix, left) = a.split_at(common);
    let (_, right) = b.split_at(common);
    let run = prefix.iter().rev().take_while(|c| c.is_ascii_digit()).count();
    let digits = |s: &[u8]| s.iter().take_while(|c| c.is_ascii_digit()).count();
    let leading = |s: &[u8]| s.first().is_some_and(u8::is_ascii_digit);
    if run == 0 {
        if leading(left) && leading(right) && !left.starts_with(b"0") && !right.starts_with(b"0") {
            return digits(left).cmp(&digits(right)).then_with(|| left.cmp(right));
        }
    } else {
        let start = prefix.len() - run;
        if prefix.get(start) != Some(&b'0') {
            return digits(left).cmp(&digits(right)).then_with(|| left.cmp(right));
        }
        if prefix[start..].iter().all(|&c| c == b'0') {
            match (leading(left), leading(right)) {
                (true, false) => return Ordering::Less,
                (false, true) => return Ordering::Greater,
                _ => (),
            }
        }
    }
    left.cmp(right)
}

struct Row<H: HashKind> {
    name: Range<usize>,
    target: Option<Range<usize>>,
    id: Id<H>,
}

fn list<H: HashKind>(peer: Peer, opts: &Options, out: &mut dyn Write) -> io::Result<bool> {
    let mut arena = Vec::new();
    let mut rows = Vec::new();
    let session = peer.list::<H>(|item| {
        let Some(id) = item.id else { return Ok(()) };
        let target = item.symref.map(|target| {
            let start = arena.len();
            arena.extend_from_slice(target);
            start..arena.len()
        });
        let start = arena.len();
        arena.push(b'/');
        let name_start = arena.len();
        arena.extend_from_slice(item.name);
        if opts.matches(&arena[start..]) {
            rows.push(Row { name: name_start..arena.len(), target, id });
        }
        if let Some(id) = item.peeled {
            arena.extend_from_slice(b"^{}");
            if opts.matches(&arena[start..]) {
                rows.push(Row { name: name_start..arena.len(), target: None, id });
            }
        }
        Ok(())
    })?;
    session.finish()?;
    // Without --sort, peeled entries immediately follow their tag even
    // when another ref sorts between the two (v1, v1^{}, v10).
    if opts.sorted {
        rows.sort_unstable_by(|a, b| {
            let (left, right) = (&arena[a.name.clone()], &arena[b.name.clone()]);
            let order = if opts.version { version_order(left, right) } else { left.cmp(right) };
            if opts.descending { order.reverse() } else { order }
        });
    }
    if opts.format {
        writeln!(out, "object-format: {}", H::FORMAT.name())?;
    }
    for row in &rows {
        let name = &arena[row.name.clone()];
        if opts.symref
            && let Some(target) = &row.target
        {
            out.write_all(b"ref: ")?;
            out.write_all(&arena[target.clone()])?;
            out.write_all(b"\t")?;
            out.write_all(name)?;
            out.write_all(b"\n")?;
        }
        out.write_all(row.id.hex().as_bytes())?;
        out.write_all(b"\t")?;
        out.write_all(name)?;
        out.write_all(b"\n")?;
    }
    Ok(!rows.is_empty())
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let layout = &ctx.repo.layout;
    execute(&ctx.repo.config, Some(layout), transfer::setup_dir(layout, &ctx.cwd), ctx.out, args)
}

pub(crate) fn standalone(ctx: &mut crate::Standalone<'_>, args: &[OsString]) -> Result<ExitStatus> {
    execute(&ctx.config, None, &ctx.cwd, ctx.out, args)
}

fn execute(
    config: &Config,
    layout: Option<&Layout>,
    cwd: &Path,
    out: &mut dyn Write,
    args: &[OsString],
) -> Result<ExitStatus> {
    let mut args = args.iter().map(|s| s.as_bytes()).peekable();
    let mut opts = Options::default();
    let mut server = Vec::new();
    let mut upload = None;
    while let Some(arg) = args.next_if(|a| a.starts_with(b"-") && *a != b"-") {
        match arg {
            b"--" => break,
            b"--upload-pack" | b"--exec" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                upload = Some(OsStr::from_bytes(value));
            }
            _ if let Some(value) = arg.strip_prefix(b"--upload-pack=").or_else(|| arg.strip_prefix(b"--exec=")) => {
                upload = Some(OsStr::from_bytes(value));
            }
            b"-o" | b"--server-option" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                server.push(value.to_vec());
            }
            _ if let Some(value) = arg.strip_prefix(b"--server-option=").or_else(|| arg.strip_prefix(b"-o")) => {
                server.push(value.to_vec());
            }
            b"--heads" | b"--branches" => opts.branches = true,
            b"--tags" => opts.tags = true,
            b"--refs" => opts.refs = true,
            b"--symref" => opts.symref = true,
            b"--show-object-format" => opts.format = true,
            b"--get-url" => opts.get_url = true,
            b"--quiet" => opts.quiet = true,
            b"--exit-code" => opts.exit_code = true,
            _ if arg == b"--sort" || arg.starts_with(b"--sort=") => {
                let Some(sort) = arg.strip_prefix(b"--sort=").or_else(|| args.next()) else {
                    return Ok(ExitStatus::Usage);
                };
                opts.sorted = true;
                opts.descending = sort.starts_with(b"-");
                opts.version = match sort.strip_prefix(b"-").unwrap_or(sort) {
                    b"refname" => false,
                    b"version:refname" | b"v:refname" => true,
                    key if layout.is_none() => {
                        let field = key.strip_prefix(b"version:").or_else(|| key.strip_prefix(b"v:")).unwrap_or(key);
                        let atom =
                            field.strip_prefix(b"*").unwrap_or(field).split(|&b| b == b':').next().unwrap_or_default();
                        if matches!(
                            atom,
                            b"objecttype"
                                | b"objectsize"
                                | b"objectname"
                                | b"deltabase"
                                | b"tree"
                                | b"parent"
                                | b"numparent"
                                | b"object"
                                | b"type"
                                | b"tag"
                                | b"author"
                                | b"authorname"
                                | b"authoremail"
                                | b"authordate"
                                | b"committer"
                                | b"committername"
                                | b"committeremail"
                                | b"committerdate"
                                | b"tagger"
                                | b"taggername"
                                | b"taggeremail"
                                | b"taggerdate"
                                | b"creator"
                                | b"creatordate"
                                | b"describe"
                                | b"subject"
                                | b"body"
                                | b"trailers"
                                | b"contents"
                                | b"signature"
                                | b"raw"
                                | b"ahead-behind"
                                | b"is-base"
                        ) {
                            return Err(Error::invalid(format!(
                                "not a git repository, but the field '{}' requires access to object data",
                                String::from_utf8_lossy(field)
                            )));
                        }
                        return Err(Error::unsupported("ls-remote sort key"));
                    }
                    _ => return Err(Error::unsupported("ls-remote sort key")),
                };
            }
            [b'-', flags @ ..] if !flags.starts_with(b"-") => {
                for flag in flags {
                    match flag {
                        b'h' | b'b' => opts.branches = true,
                        b't' => opts.tags = true,
                        b'q' => opts.quiet = true,
                        _ => return Ok(ExitStatus::Usage),
                    }
                }
            }
            _ => return Err(Error::unsupported("ls-remote option")),
        }
    }
    if opts.version
        && (config.raw("versionsort.suffix").is_some() || config.raw("versionsort.prereleasesuffix").is_some())
    {
        return Err(Error::unsupported("configured version sort suffixes"));
    }
    let requested = args.next();
    let remote = fetch_remote(config, layout, requested)?;
    if opts.get_url {
        out.write_all(&remote.url).and_then(|()| out.write_all(b"\n")).map_err(output_error)?;
        return Ok(ExitStatus::Success);
    }
    opts.patterns = args.map(|arg| Pattern::new(&[b"*/", arg].concat(), false, false)).collect();
    let server = transfer::server::Options::select(config, remote.name, &server)?;
    let configured = remote.field(config, b".uploadpack")?;
    let upload = upload.or_else(|| configured.last().copied().map(OsStr::from_bytes));
    let peer =
        transfer::contact(config, cwd, (remote.name, &remote.url), upload, None, None, transfer::Controls::default())?
            .ok_or_else(|| Error::invalid(transfer::INITIAL_CONTACT))?;
    let peer = server.apply(peer)?;
    if requested.is_none() && !opts.quiet {
        let _ = writeln!(io::stderr().lock(), "From {}", String::from_utf8_lossy(&remote.url));
    }
    let found = match peer.format() {
        Format::Sha1 => list::<Sha1>(peer, &opts, out),
        Format::Sha256 => list::<Sha256>(peer, &opts, out),
    }
    .map_err(transport_error)?;
    Ok(if opts.exit_code && !found { ExitStatus::NoMatch } else { ExitStatus::Success })
}
