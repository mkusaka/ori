mod legacy;
use crate::{Context, ExitStatus, merge, output_error, ranges, revision};
use fori_core::{Error, Format, HashKind, Id, Result, Sha1, Sha256};
use fori_diff::{
    merge::Options,
    text::{Whitespace, merge::Favor},
};
use fori_history::{Peel, peel};
use fori_odb::ObjectStore;
use std::{
    ffi::OsString,
    io::{self, BufRead, Write},
    os::unix::ffi::OsStrExt,
};

struct Request<'a> {
    opts: Options<'a>,
    stdin: bool,
    nul: bool,
    quote: bool,
    names_only: bool,
    quiet: bool,
    attribute_source: Option<&'a [u8]>,
    messages: Option<bool>,
    unrelated: bool,
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let source = std::env::var_os("GIT_ATTR_SOURCE");
    dispatch(ctx, args, source.as_deref().map(OsStrExt::as_bytes))
}

pub(super) fn sourced(ctx: &mut Context<'_>, args: &[OsString], source: &[u8]) -> Result<ExitStatus> {
    dispatch(ctx, args, Some(source))
}

fn dispatch(ctx: &mut Context<'_>, args: &[OsString], source: Option<&[u8]>) -> Result<ExitStatus> {
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, args, source),
        Format::Sha256 => execute::<Sha256>(ctx, args, source),
    }
}

fn execute<H: HashKind>(ctx: &mut Context<'_>, args: &[OsString], source: Option<&[u8]>) -> Result<ExitStatus> {
    let mut req = Request {
        opts: merge::settings(&ctx.repo.config)?,
        stdin: false,
        nul: false,
        quote: ctx.repo.config.boolean("core.quotepath", true)?,
        names_only: false,
        quiet: false,
        attribute_source: source,
        messages: None,
        unrelated: false,
    };
    let renames = req.opts.renames.unwrap_or_default();
    let mut args = args.iter().map(|s| s.as_bytes());
    let mut base = None;
    let mut names = Vec::new();
    const LONG: &[&[u8]] = &[
        b"--write-tree",
        b"--trivial-merge",
        b"--messages",
        b"--quiet",
        b"--name-only",
        b"--allow-unrelated-histories",
        b"--stdin",
        b"--merge-base",
        b"--strategy-option",
    ];
    let (mut trivial, mut write_tree, mut other_option) = (false, false, false);
    while let Some(arg) = args.next() {
        let (word, value) = crate::options::long_spelling(arg, LONG)?;
        if value.is_some() && !matches!(word, b"--merge-base" | b"--strategy-option") && LONG.contains(&word) {
            return crate::options::no_value(word.strip_prefix(b"--").unwrap_or(word), true);
        }
        if value.is_some() && word == b"--no-merge-base" {
            return crate::options::no_value(b"merge-base", false);
        }
        other_option |= word.starts_with(b"-")
            && !matches!(word, b"--trivial-merge" | b"--write-tree" | b"--" | b"--end-of-options");
        match word {
            b"--write-tree" => write_tree = true,
            b"--trivial-merge" => trivial = true,
            b"--stdin" => {
                req.stdin = true;
                req.nul = true;
            }
            b"-z" => req.nul = true,
            b"--messages" => req.messages = Some(true),
            b"--no-messages" => req.messages = Some(false),
            b"--name-only" => req.names_only = true,
            b"--quiet" => req.quiet = true,
            b"--allow-unrelated-histories" => req.unrelated = true,
            b"--merge-base" => {
                base = Some(value.or_else(|| args.next()).ok_or_else(|| Error::invalid("missing merge base"))?)
            }
            b"--no-merge-base" => base = None,
            b"--" | b"--end-of-options" => {
                names.extend(args);
                break;
            }
            _ if word == b"--strategy-option" || arg.starts_with(b"-X") => {
                let value = value.or_else(|| arg.strip_prefix(b"-X").filter(|s| !s.is_empty())).or_else(|| args.next());
                match value {
                    Some(b"ours") => req.opts.favor = Favor::Ours,
                    Some(b"theirs") => req.opts.favor = Favor::Theirs,
                    Some(b"no-renames") => req.opts.renames = None,
                    Some(b"histogram" | b"diff-algorithm=histogram") => (),
                    Some(b"ignore-space-change") => req.opts.whitespace = Whitespace::IgnoreChange,
                    Some(b"find-renames") => req.opts.renames = Some(renames),
                    Some(value) if let Some(score) = value.strip_prefix(b"find-renames=") => {
                        req.opts.renames = Some(fori_diff::merge::Renames {
                            minimum: crate::diff_tree::options::score(score, "invalid rename threshold")?,
                            ..renames
                        });
                    }
                    _ => return Err(Error::unsupported("merge strategy option")),
                }
            }
            [b'-', b'-', option @ ..] => {
                eprintln!("error: unknown option `{}'", String::from_utf8_lossy(option));
                return crate::help::usage_error(b"merge-tree");
            }
            [b'-', option, ..] => {
                eprintln!("error: unknown switch `{}'", char::from(*option));
                return crate::help::usage_error(b"merge-tree");
            }
            _ => {
                names.push(arg);
                names.extend(args);
                break;
            }
        }
    }
    if trivial || !req.stdin && !write_tree && names.len() == 3 {
        if other_option || write_tree {
            return Err(Error::invalid("--trivial-merge is incompatible with all other options"));
        }
        let [base, ours, theirs] = names.as_slice() else { return crate::help::usage_error(b"merge-tree") };
        if source.is_some() {
            return Err(Error::unsupported("legacy merge-tree attribute source"));
        }
        return legacy::report::<H>(ctx, [base, ours, theirs]);
    }
    if req.quiet {
        if base.is_some() {
            return Err(Error::unsupported("merge-tree quiet with an explicit merge base"));
        }
        for (set, name) in [
            (req.messages == Some(true), "--messages"),
            (req.names_only, "--name-only"),
            (req.stdin, "--stdin"),
            (req.nul, "-z"),
        ] {
            if set {
                return Err(Error::invalid(format!("options '--quiet' and '{name}' cannot be used together")));
            }
        }
    }
    let objects = ctx.objects::<H>()?;
    if !req.stdin {
        let [left, right] = names.as_slice() else {
            return crate::help::usage_error(b"merge-tree");
        };
        return req.one(ctx, &objects, base, [left, right]);
    }
    if base.is_some() {
        return Err(Error::invalid("options '--merge-base' and '--stdin' cannot be used together"));
    }
    let mut input = io::stdin().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line).map_err(|e| Error::io("read", "stdin", e))? == 0 {
            break;
        }
        let mut parts = line.trim_ascii().split(|b| *b == b' ');
        let (base, names) = match (parts.next(), parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(a), Some(b), None, None, None) if b != b"--" => (None, [a, b]),
            (Some(base), Some(b"--"), Some(a), Some(b), None) => (Some(base), [a, b]),
            _ => {
                return Err(Error::invalid(format!(
                    "malformed input line: '{}'.",
                    String::from_utf8_lossy(line.split(|b| *b == b' ').next().unwrap_or_default().trim_ascii())
                )));
            }
        };
        // A streaming request may already have emitted earlier trees. Never
        // offer a handoff after consuming the caller's input.
        req.one(ctx, &objects, base, names).map_err(|e| match e.reason() {
            fori_core::Reason::Unsupported(reason) => Error::invalid(format!("cannot merge input: {reason}")),
            _ => e,
        })?;
        ctx.out.flush().map_err(output_error)?;
    }
    Ok(ExitStatus::Success)
}

impl Request<'_> {
    fn one<H: HashKind>(
        &self,
        ctx: &mut Context<'_>,
        objects: &ObjectStore<H>,
        base: Option<&[u8]>,
        names: [&[u8]; 2],
    ) -> Result<ExitStatus> {
        let [left, right] = names;
        let opts = Options { labels: [base.unwrap_or_default(), left, right], ..self.opts };
        let input = if let Some(base) = base {
            let mut buf = Vec::new();
            let mut tree = |name| {
                let id = revision::resolve::<H>(ctx, name)?.id;
                let (id, _) = peel(objects, id, Peel::Tags, &mut buf)?;
                revision::tree(objects, id, &mut buf)
            };
            merge::Input::Trees([tree(base)?, tree(left)?, tree(right)?])
        } else {
            let mut tips = [Id::null(); 2];
            for (tip, name) in tips.iter_mut().zip(names) {
                *tip = match if name.is_empty() {
                    Err(Error::invalid("Needed a single revision"))
                } else {
                    ranges::commit(ctx, objects, name)
                } {
                    Ok(id) => id,
                    Err(e)
                        if !self.stdin
                            && (revision::unresolved_operand(&e)
                                || matches!(e.reason(), fori_core::Reason::Invalid(msg) if msg == "expected commit")) =>
                    {
                        eprintln!("merge-tree: {} - not something we can merge", String::from_utf8_lossy(name));
                        return Ok(ExitStatus::Failure);
                    }
                    Err(e) => return Err(e),
                };
            }
            merge::Input::Heads(tips, self.unrelated)
        };
        let attr_tree = self
            .attribute_source
            .map(|name| {
                let mut buf = Vec::new();
                revision::resolve::<H>(ctx, name).and_then(|rev| revision::tree(objects, rev.id, &mut buf))
            })
            .transpose()?;
        let (merged, _) = merge::integrate_with_source(ctx, objects, input, &opts, attr_tree)?;
        let clean = merged.plan.clean();
        if self.quiet {
            return Ok(if clean { ExitStatus::Success } else { ExitStatus::Failure });
        }
        let end = if self.nul { 0 } else { b'\n' };
        let mut out = Vec::new();
        if self.stdin {
            out.extend_from_slice(if clean { b"1\0" } else { b"0\0" });
        }
        out.extend_from_slice(merged.root.hex().as_bytes());
        out.push(end);
        for (path, stages) in &merged.plan.conflicts {
            for (stage, item) in (1..=3).zip(stages) {
                let Some(item) = item else { continue };
                if !self.names_only {
                    write!(out, "{:06o} {} {stage}\t", item.mode, item.id).map_err(output_error)?;
                }
                if self.nul {
                    out.extend_from_slice(path);
                } else {
                    fori_diff::quote_path(&mut out, path, self.quote);
                }
                out.push(end);
                if self.names_only {
                    break;
                }
            }
        }
        if self.messages.unwrap_or(!clean) {
            out.push(end);
            merge::display(&mut out, &merged.plan, names, self.nul)?;
            merge::submodule_advice(&merged.plan, &ctx.repo.config)?;
        }
        if self.stdin {
            out.push(0);
        }
        merge::install(objects, &merged.plan)?;
        ctx.out.write_all(&out).map_err(output_error)?;
        Ok(if clean { ExitStatus::Success } else { ExitStatus::Failure })
    }
}
