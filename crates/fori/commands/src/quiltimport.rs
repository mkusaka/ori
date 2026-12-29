//! Prepare the complete series before reporting or applying its first entry.
//! Quilt's per-patch commit is plumbing, not an invocation of `git am`.
use crate::{
    Context, ExitStatus,
    apply::MailPatch,
    effects::refs,
    mail::Mail,
    output_error,
    working::{self, LockedIndex, Updates},
};
use fori_core::{Error, Format, HashKind, ObjectKind, Result, Sha1, Sha256};
use fori_refs::{Change, Edit, Expected, Follow, RefName};
use std::{
    ffi::{OsStr, OsString},
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

#[derive(Default)]
struct Options {
    dry: bool,
    keep: bool,
    patches: PathBuf,
    series: PathBuf,
    author: Vec<u8>,
}
struct Patch {
    name: Vec<u8>,
    patch: Vec<u8>,
    author: Vec<u8>,
    message: Vec<u8>,
    report: Vec<u8>,
}
fn identity(name: &[u8], email: &[u8]) -> Result<Vec<u8>> {
    if name.is_empty()
        || email.is_empty()
        || name.iter().chain(email).any(|b| matches!(b, b'<' | b'>' | b'\n' | b'\r' | 0))
    {
        return Err(Error::invalid("malformed --author parameter"));
    }
    Ok([name, b" <", email, b">"].concat())
}
fn parse(args: &[OsString]) -> Result<Options> {
    let mut opts = Options {
        patches: std::env::var_os("QUILT_PATCHES").unwrap_or_default().into(),
        series: std::env::var_os("QUILT_SERIES").unwrap_or_default().into(),
        ..Default::default()
    };
    let mut args = args.iter();
    while let Some(word) = args.next() {
        let last = args.len() == 0;
        let mut parts = word.as_bytes().splitn(2, |&b| b == b'=');
        let key = parts.next().unwrap_or_default();
        let mut value = || {
            parts
                .next()
                .or_else(|| args.next().map(|s| s.as_bytes()))
                .ok_or_else(|| Error::invalid("missing quiltimport option value"))
        };
        match word.as_bytes() {
            b"-n" | b"--dry-run" => opts.dry = true,
            b"--keep-non-patch" => opts.keep = true,
            b"--" if last => break,
            _ if key == b"--series" => opts.series = PathBuf::from(OsStr::from_bytes(value()?)),
            _ if key == b"--patches" => opts.patches = PathBuf::from(OsStr::from_bytes(value()?)),
            _ if key == b"--author" => {
                let raw = value()?;
                let mut pair = raw.splitn(2, |&b| b == b'<');
                let name = pair.next().unwrap_or_default().trim_ascii_end();
                let email = pair.next().and_then(|s| s.strip_suffix(b">")).unwrap_or_default();
                opts.author = identity(name, email)?;
            }
            _ => return Err(Error::refused_option("quiltimport", word.as_bytes())),
        }
    }
    if opts.patches.as_os_str().is_empty() {
        opts.patches = "patches".into();
    }
    if opts.series.as_os_str().is_empty() {
        opts.series = opts.patches.join("series");
    }
    Ok(opts)
}
fn prepare(ctx: &Context<'_>, opts: &Options) -> Result<(Vec<Patch>, Vec<u8>)> {
    let file = ctx.cwd.join(&opts.series);
    let series = fs::read(&file).map_err(|e| Error::io("read", &file, e))?;
    let mut steps = Vec::new();
    let mut report = Vec::new();
    for line in series.split(|&b| b == b'\n') {
        let mut fields =
            line.split(u8::is_ascii_whitespace).filter(|s| !s.is_empty()).take_while(|s| !s.starts_with(b"#"));
        let Some(name) = fields.next() else { continue };
        if fields.next().is_some_and(|v| v != b"-p1") || fields.next().is_some() {
            return Err(Error::refused("quiltimport --series: only -p1 is supported"));
        }
        let path = Path::new(OsStr::from_bytes(name));
        if !path.components().all(|c| matches!(c, std::path::Component::Normal(_)))
            || name.iter().any(|b| b"\\*?[".contains(b))
        {
            return Err(Error::refused("quiltimport --series: patch name"));
        }
        let path = ctx.cwd.join(&opts.patches).join(path);
        report.extend_from_slice(name);
        if !path.is_file() {
            report.extend_from_slice(b" doesn't exist. Skipping.\n");
            continue;
        }
        report.push(b'\n');
        let raw = fs::read(&path).map_err(|e| Error::io("read", &path, e))?;
        let mail = Mail::for_quilt(&raw, opts.keep)?;
        if mail.patch.is_empty() {
            return Err(Error::refused("quiltimport --series: empty patch"));
        }
        let field = |prefix: &[u8]| {
            mail.metadata.split(|&b| b == b'\n').find_map(|s| s.strip_prefix(prefix)).unwrap_or_default()
        };
        let mut author = match (field(b"Author: "), field(b"Email: ")) {
            (b"", b"") if opts.author.is_empty() && !opts.dry => {
                return Err(Error::refused("quiltimport: missing --author for patch without author"));
            }
            (b"", b"") => opts.author.clone(),
            (name, email) => identity(name, email)?,
        };
        if !opts.dry {
            let date = std::str::from_utf8(field(b"Date: ")).map_err(|_| Error::invalid("invalid quilt date"))?;
            author.push(b' ');
            author.extend_from_slice(fori_repo::parse_date(date)?.as_bytes());
        }
        let subject = field(b"Subject: ");
        let subject = if subject.is_empty() { name.strip_suffix(b".patch").unwrap_or(name) } else { subject };
        let message = [subject, b"\n\n", &mail.message].concat();
        steps.push(Patch {
            name: name.to_vec(),
            patch: mail.patch,
            author,
            message,
            report: std::mem::take(&mut report),
        });
    }
    Ok((steps, report))
}

pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    let opts = parse(args)?;
    for (path, missing, label) in [
        (&opts.patches, !ctx.cwd.join(&opts.patches).is_dir(), "directory"),
        (&opts.series, !ctx.cwd.join(&opts.series).is_file(), "file"),
    ] {
        if missing {
            ctx.line(format!("The \"{}\" {label} does not exist.", path.display()).as_bytes())?;
            return Ok(ExitStatus::Failure);
        }
    }
    let config = &ctx.repo.config;
    if ctx.repo.layout.git_dir.join("rebase-apply").symlink_metadata().is_ok() {
        return Err(Error::refused("quiltimport: rebase-apply already exists"));
    }
    if config.boolean("mailinfo.scissors", false)? {
        return Err(Error::refused("quiltimport with mailinfo.scissors"));
    }
    if config.get("i18n.commitencoding").is_some_and(|s| !s.eq_ignore_ascii_case(b"utf-8")) {
        return Err(Error::refused("quiltimport with non-UTF-8 i18n.commitEncoding"));
    }
    let (steps, tail) = prepare(ctx, &opts)?;
    if opts.dry {
        for patch in steps {
            ctx.out.write_all(&patch.report).map_err(output_error)?;
            if patch.author.is_empty() {
                eprintln!("No author found in {}", String::from_utf8_lossy(&patch.name));
            }
        }
    } else if !steps.is_empty() {
        match ctx.repo.layout.format {
            Format::Sha1 => import::<Sha1>(ctx, &steps)?,
            Format::Sha256 => import::<Sha256>(ctx, &steps)?,
        }
    }
    ctx.out.write_all(&tail).map_err(output_error)?;
    Ok(ExitStatus::Success)
}

fn import<H: HashKind>(ctx: &mut Context<'_>, steps: &[Patch]) -> Result<()> {
    ctx.root()?;
    if !ctx.repo.layout.prefix.is_empty() {
        return Err(Error::refused("quiltimport outside the worktree root"));
    }
    if ctx.repo.config.boolean("core.sparsecheckout", false)? {
        return Err(Error::refused("quiltimport with core.sparseCheckout"));
    }
    if ctx.repo.config.boolean("commit.gpgsign", false)? {
        return Err(Error::refused("quiltimport with commit.gpgSign"));
    }
    working::check_write_config(ctx)?;
    refs::log_policy(ctx)?;
    let objects = ctx.objects::<H>()?;
    let refs = refs::store::<H>(ctx)?;
    let name = RefName::new(b"HEAD")?;
    let mut head = refs.resolve(name)?.id.ok_or_else(|| Error::refused("quiltimport with unborn HEAD"))?;
    let plans = steps.iter().map(|step| MailPatch::check::<H>(ctx, &step.patch)).collect::<Result<Vec<_>>>()?;
    ctx.repo.config.committer()?;
    for (step, plan) in steps.iter().zip(plans) {
        ctx.out.write_all(&step.report).map_err(output_error)?;
        if plan.apply::<H>(ctx)? != ExitStatus::Success {
            return Err(Error::invalid("quilt patch did not apply"));
        }
        let locked = LockedIndex::<H>::take(ctx)?;
        let updates = Updates::for_image(locked.base());
        let mut checked = locked.check(ctx, updates)?;
        let tree = checked.tree(ctx, &objects)?;
        checked.refresh(ctx)?;
        let committer = ctx.repo.config.committer()?;
        let mut raw = format!("tree {tree}\nparent {head}\nauthor ").into_bytes();
        for part in [step.author.as_slice(), b"\ncommitter ", &committer, b"\n\n", &step.message] {
            raw.extend_from_slice(part);
        }
        let id = objects.write(ObjectKind::Commit, &raw)?;
        let message = [b"quiltimport: ".as_slice(), &step.name].concat();
        let edit = Edit {
            name,
            expected: Expected::Id(head),
            change: Change::Set(id),
            follow: Follow::Dereference,
            message: &message,
        };
        refs::publish_as(ctx, &*refs, &[edit], &committer)?;
        head = id;
    }
    Ok(())
}
