mod letter;
mod state;
use crate::{
    Context, ExitStatus,
    apply::{MailPatch, MailResult},
    effects::{
        hooks::{Hook, Outcome},
        refs, sequence,
    },
    mail, output_error, revision,
    stage::{Snapshot, Store},
    working::{LockedIndex, Updates},
};
use fori_core::{Error, Format, HashKind, Id, ObjectKind, Reason, Result, Sha1, Sha256};
use fori_odb::ObjectStore;
use fori_refs::{Change, Edit, Expected, Follow, RefName, RefStore};
use letter::Letter;
use state::State;
pub(crate) use state::{decode as decode_options, encode as encode_options};
use std::{ffi::OsString, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, PartialEq, Default)]
enum Action {
    #[default]
    Start,
    Continue,
    AllowEmpty,
    Retry,
    Skip,
    Abort,
    Quit,
    Show(bool),
}
#[derive(Clone, Default)]
struct Options<'a> {
    action: Action,
    quiet: bool,
    no_verify: bool,
    interactive: bool,
    three: Option<bool>,
    files: Vec<&'a OsString>,
    mail: mail::Options,
    format: &'a [u8],
    keep_cr: bool,
    signoff: bool,
    signing: Option<Vec<u8>>,
    explicit_sign: bool,
    explicit_scissors: bool,
    explicit_quoted: bool,
    apply: Vec<OsString>,
    ignore_date: bool,
    committer_date: bool,
    empty: &'a [u8],
}
fn apply_arg(arg: &[u8]) -> bool {
    matches!(
        arg,
        b"--reject"
            | b"--no-reject"
            | b"--ignore-space-change"
            | b"--ignore-whitespace"
            | b"--no-ignore-space-change"
            | b"--no-ignore-whitespace"
            | [b'-', b'C' | b'p', _, ..]
    ) || [b"--whitespace=".as_slice(), b"--directory=", b"--include=", b"--exclude="].iter().any(|s| arg.starts_with(s))
}
pub(crate) fn run(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    fori_index::buffers::reuse(|| dispatch(ctx, args)).inspect_err(|e| crate::sequence::recovery(e, "am", args))
}

fn dispatch(ctx: &mut Context<'_>, args: &[OsString]) -> Result<ExitStatus> {
    ctx.root()?;
    let recovery = match args {
        [arg] if arg == "--abort" => Action::Abort,
        [arg] if arg == "--quit" => Action::Quit,
        [arg] if arg == "--skip" => Action::Skip,
        _ => Action::Start,
    };
    if recovery == Action::Skip && sequence::Apply::at(ctx).path().join("rebasing").symlink_metadata().is_ok() {
        return crate::sequence::rebase::skip_mail(ctx);
    }
    if matches!(recovery, Action::Quit | Action::Abort)
        && !State::has_counters(ctx)
        && sequence::Apply::remove_stray(ctx, recovery == Action::Quit)?
    {
        return Ok(ExitStatus::Success);
    }
    let config = &ctx.repo.config;
    let mut opts = Options {
        mail: mail::Options::configured(config)?,
        keep_cr: config.boolean("am.keepcr", false)?,
        signing: config.boolean("commit.gpgsign", false)?.then(Vec::new),
        ..Options::default()
    };
    opts.mail.message_id = config.boolean("am.messageid", false)?;
    let current = State::find(ctx, &mut opts, recovery)?;
    let saved = opts.clone();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let action = match arg.as_bytes() {
            b"--continue" | b"--resolved" | b"-r" => Action::Continue,
            b"--skip" => Action::Skip,
            b"--retry" => Action::Retry,
            b"-i" | b"--interactive" | b"--no-interactive" => {
                opts.interactive = arg != "--no-interactive";
                continue;
            }
            b"--allow-empty" => Action::AllowEmpty,
            b"--utf8" | b"-u" | b"--no-utf8" => {
                opts.mail.no_convert = arg == "--no-utf8";
                continue;
            }
            s if apply_arg(s) => {
                opts.apply.push(arg.clone());
                continue;
            }
            b"-C" | b"-p" | b"--directory" | b"--whitespace" | b"--include" | b"--exclude" => {
                let Some(value) = args.next() else { return Ok(ExitStatus::Usage) };
                let mut key = arg.clone();
                if arg.as_bytes().starts_with(b"--") {
                    key.push("=");
                }
                key.push(value);
                opts.apply.push(key);
                continue;
            }
            s if s == b"--empty" || s.starts_with(b"--empty=") => {
                let Some(value) =
                    arg.as_bytes().strip_prefix(b"--empty=").or_else(|| args.next().map(|s| s.as_bytes()))
                else {
                    return Ok(ExitStatus::Usage);
                };
                if !matches!(value, b"stop" | b"drop" | b"keep") {
                    eprintln!("error: invalid value for '--empty': '{}'", String::from_utf8_lossy(value));
                    return Ok(ExitStatus::Usage);
                }
                opts.empty = value;
                continue;
            }
            b"--no-patch-format" => {
                opts.format = b"";
                continue;
            }
            s if s.starts_with(b"--patch-format=") || s == b"--patch-format" => {
                let Some(value) = s.strip_prefix(b"--patch-format=").or_else(|| args.next().map(|s| s.as_bytes()))
                else {
                    eprintln!("error: option `patch-format' requires a value");
                    return Ok(ExitStatus::Usage);
                };
                if !matches!(value, b"mbox" | b"mboxrd" | b"stgit" | b"stgit-series" | b"hg") {
                    eprintln!("error: invalid value for '--patch-format': '{}'", String::from_utf8_lossy(value));
                    return Ok(ExitStatus::Usage);
                }
                opts.format = value;
                continue;
            }
            s if s == b"--quoted-cr" || s.starts_with(b"--quoted-cr=") => {
                let Some(value) = s.strip_prefix(b"--quoted-cr=").or_else(|| args.next().map(|s| s.as_bytes())) else {
                    return Ok(ExitStatus::Usage);
                };
                opts.explicit_quoted = true;
                opts.mail.quoted_cr = mail::QuotedCr::parse(value)?;
                continue;
            }
            b"-b" | b"--binary" => {
                eprintln!(
                    "The -b/--binary option has been a no-op for long time, and\nit will be removed. Please do not use it anymore."
                );
                continue;
            }
            b"--keep-cr" | b"--no-keep-cr" => {
                opts.keep_cr = arg == "--keep-cr";
                continue;
            }
            b"-c" | b"--scissors" | b"--no-scissors" => {
                opts.explicit_scissors = true;
                opts.mail.scissors = arg != "--no-scissors";
                continue;
            }
            b"-k" | b"--keep" | b"--keep-non-patch" | b"--no-keep" | b"--no-keep-non-patch" => {
                opts.mail.keep = matches!(arg.as_bytes(), b"-k" | b"--keep");
                opts.mail.brackets = arg == "--keep-non-patch";
                continue;
            }
            b"-m" | b"--message-id" | b"--no-message-id" => {
                opts.mail.message_id = arg != "--no-message-id";
                continue;
            }
            b"-s" | b"--signoff" | b"--no-signoff" => {
                opts.explicit_sign = true;
                opts.signoff = arg != "--no-signoff";
                continue;
            }
            // Unlike --signoff, a signing option is not saved. A resumed session starts from the configuration.
            s if let Some(value) = crate::sequence::signing_option(s) => {
                opts.signing = value;
                continue;
            }
            b"--ignore-date" => {
                opts.ignore_date = true;
                continue;
            }
            b"--committer-date-is-author-date" => {
                opts.committer_date = true;
                continue;
            }
            b"--abort" => Action::Abort,
            b"--quit" => Action::Quit,
            b"--show-current-patch" | b"--show-current-patch=raw" => Action::Show(false),
            b"--show-current-patch=diff" => Action::Show(true),
            b"-3" | b"--3way" | b"--no-3way" => {
                opts.three = Some(arg != "--no-3way");
                continue;
            }
            b"--no-verify" | b"--verify" => {
                opts.no_verify = arg == "--no-verify";
                continue;
            }
            b"--quiet" | b"-q" | b"--no-quiet" => {
                opts.quiet = arg != "--no-quiet";
                continue;
            }
            b"--" => {
                opts.files.extend(args);
                break;
            }
            [b'-', _, ..] => return Err(Error::unsupported("am option")),
            _ => {
                opts.files.push(arg);
                continue;
            }
        };
        if opts.action != Action::Start && opts.action != action {
            return Ok(ExitStatus::Usage);
        }
        opts.action = action;
    }
    if opts.action != Action::Start && !opts.files.is_empty() {
        return Ok(ExitStatus::Usage);
    }
    if opts.interactive
        && opts.action == Action::Start
        && (opts.files.is_empty() || opts.files.iter().any(|f| *f == "-"))
    {
        return Err(Error::invalid("interactive mode requires patches on the command line"));
    }
    crate::apply::validate_mail_options(ctx, &opts.apply)?;
    match ctx.repo.layout.format {
        Format::Sha1 => execute::<Sha1>(ctx, opts, current, saved),
        Format::Sha256 => execute::<Sha256>(ctx, opts, current, saved),
    }
}
// Raw mail, decoded fields and patches coexist until the session is staged.
const MAIL_BYTES: usize = 64 << 20;
const MAX_LETTERS: usize = 65_536;

fn input(ctx: &Context<'_>, opts: &Options<'_>) -> Result<Option<Vec<Vec<u8>>>> {
    let files = opts.files.as_slice();
    let mut budget = crate::bounded::Budget::new(MAIL_BYTES);
    let mut letters = Vec::new();
    let mut converted = crate::bounded::Budget::new(MAIL_BYTES);
    let mut append = |raw: Vec<u8>| -> Result<()> {
        converted.charge(raw.len())?;
        if letters.len() >= MAX_LETTERS {
            return Err(Error::invalid("too many am letters"));
        }
        letters.try_reserve(1).map_err(|_| Error::invalid("am series allocation"))?;
        letters.push(raw);
        Ok(())
    };
    let stdin = OsString::from("-");
    let default = [&stdin];
    let inputs = if files.is_empty() { &default[..] } else { files };
    let split_error = || Error::invalid("Failed to split patches.");
    let series_error = || {
        eprintln!("error: Only one StGIT patch series can be applied at once");
        split_error()
    };
    let mut format = opts.format;
    if format == b"stgit-series" && files.len() != 1 {
        return Err(series_error());
    }
    for &file in inputs {
        let data;
        if file == "-" {
            if format.is_empty() {
                format = b"mbox";
            }
            if format == b"stgit-series" {
                return Err(Error::invalid("expected a named StGit series file"));
            }
            data = budget.stdin()?;
        } else {
            let path = ctx.cwd.join(file);
            if path.is_dir() && matches!(format, b"" | b"mbox" | b"mboxrd") {
                if format.is_empty() {
                    format = b"mbox";
                }
                if !mail::maildir(&ctx.cwd, std::path::Path::new(file), |input, entry, size, verify| {
                    use std::io::Read;
                    budget.charge(usize::try_from(size).map_err(|_| Error::invalid("mail too large"))?)?;
                    let mut bytes = Vec::new();
                    input.take(size + 1).read_to_end(&mut bytes).map_err(|e| Error::io("read mail", entry, e))?;
                    if bytes.len() as u64 != size {
                        return Err(Error::invalid("Maildir message changed"));
                    }
                    verify()?;
                    for raw in mail::messages(&bytes, opts.keep_cr, format == b"mboxrd", true) {
                        append(raw)?;
                    }
                    Ok(())
                })? {
                    eprintln!("error: cannot split patches from {}", file.to_string_lossy());
                    return Err(Error::invalid("Failed to split patches."));
                }
                continue;
            }
            data = budget.file(&path).map_err(|err| {
                let Reason::Io { source, .. } = err.reason() else { return err };
                if !err.is_not_found() {
                    return err;
                }
                let text = source.to_string();
                let reason = text.split_once(" (os error ").map_or(text.as_str(), |(s, _)| s);
                let name = file.to_string_lossy();
                let message = format!("could not open '{name}' for reading: {reason}");
                if format.is_empty() {
                    return Error::invalid(message);
                }
                if matches!(format, b"mbox" | b"mboxrd") {
                    eprintln!("error: cannot stat {name}: {reason}");
                } else {
                    eprintln!("error: {message}");
                }
                split_error()
            })?;
            if format.is_empty() {
                let Some(detected) = letter::detect(&data) else { return Ok(None) };
                format = detected;
            }
            if matches!(format, b"mbox" | b"mboxrd") && data.trim_ascii().is_empty() {
                let name = file.to_string_lossy();
                eprintln!("error: empty mbox: '{name}'\nerror: cannot split patches from {name}");
                return Err(Error::invalid("Failed to split patches."));
            }
        }
        if format == b"stgit-series" {
            use rustix::fs::{Mode, OFlags, openat};
            use std::io::Read;
            if files.len() != 1 {
                return Err(series_error());
            }
            let path = ctx.cwd.join(file);
            let dir = path.parent().ok_or_else(|| Error::invalid("missing series directory"))?;
            for name in data.split_inclusive(|&b| b == b'\n').map(|s| s.strip_suffix(b"\n").unwrap_or(s)) {
                if name.starts_with(b"#") {
                    continue;
                }
                // Resolve every component relative to an open directory; the manifest is untrusted.
                let p = crate::work_path::parent(dir, name)?;
                let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
                let input = std::fs::File::from(
                    openat(&p.dir, p.leaf, flags, Mode::empty())
                        .map_err(|e| Error::io("open series patch", p.leaf, e.into()))?,
                );
                let meta = input.metadata().map_err(|e| Error::io("stat series patch", p.leaf, e))?;
                if !meta.is_file() {
                    return Err(Error::invalid("expected a regular series patch"));
                }
                let size = usize::try_from(meta.len()).map_err(|_| Error::invalid("series patch too large"))?;
                budget.charge(size)?;
                let mut patch = Vec::new();
                input
                    .take(meta.len() + 1)
                    .read_to_end(&mut patch)
                    .map_err(|e| Error::io("read series patch", p.leaf, e))?;
                if patch.len() != size {
                    return Err(Error::invalid("series patch changed"));
                }
                append(letter::convert(&patch, b"stgit")?)?;
            }
            if letters.is_empty() {
                return Err(Error::invalid("empty StGit series"));
            }
            break;
        } else if matches!(format, b"stgit" | b"hg") {
            let raw = letter::convert(&data, format).map_err(|err| {
                let Reason::Invalid(reason) = err.reason() else { return err };
                eprintln!("error: {reason}\nerror: could not parse patch '{}'", file.to_string_lossy());
                split_error()
            })?;
            append(raw)?;
        } else {
            for message in mail::messages(&data, opts.keep_cr, format == b"mboxrd", false) {
                append(message)?;
            }
        }
    }
    Ok(Some(letters))
}
fn config(ctx: &Context<'_>) -> Result<()> {
    let cfg = &ctx.repo.config;
    if cfg.entries().any(|(_, key, _)| {
        (key.starts_with(b"am.") || key.starts_with(b"mailinfo."))
            && !matches!(
                key,
                b"am.threeway" | b"am.messageid" | b"am.keepcr" | b"mailinfo.scissors" | b"mailinfo.quotedcr"
            )
    }) || cfg
        .get("i18n.commitencoding")
        .is_some_and(|s| !s.eq_ignore_ascii_case(b"utf-8") && !s.eq_ignore_ascii_case(b"utf8") && !mail::latin1(s))
    {
        return Err(Error::unsupported("am configuration"));
    }
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    for hook in ["applypatch-msg", "pre-applypatch", "post-applypatch"] {
        let _ = hooks.configured(hook)?;
    }
    crate::working::check_write_config(ctx)?;
    refs::log_policy(ctx)?;
    ctx.repo.config.committer()?;
    Ok(())
}
// Unlike standalone apply, am reads a full index once for the series.
fn sparse_advice<H: HashKind>(ctx: &Context<'_>, base: &Snapshot<H>) -> Result<()> {
    if base.index.extension(b"sdir").is_some() && ctx.repo.config.boolean("advice.sparseindexexpanded", true)? {
        crate::sparse_checkout::expansion_advice(ctx);
    }
    Ok(())
}

fn execute<'a, H: HashKind>(
    ctx: &mut Context<'_>,
    opts: Options<'a>,
    mut current: Option<State>,
    mut saved: Options<'a>,
) -> Result<ExitStatus> {
    let objects = ctx.objects::<H>()?;
    let refs = refs::store::<H>(ctx)?;
    let resolved = refs.resolve(RefName::new(b"HEAD")?)?;
    if current.is_some() && matches!(opts.action, Action::Abort | Action::Skip) {
        crate::sequence::check_reset_locks(ctx, &resolved.name)?;
    }
    let head = resolved.id;
    let three = opts.three.unwrap_or(ctx.repo.config.boolean("am.threeway", false)?);
    let work_dir_advice = ctx.repo.config.boolean("advice.amworkdir", true)?;
    let conflict_advice = ctx.repo.config.boolean("advice.mergeconflict", true)?;
    let mut raw_letters = Vec::new();
    let original = RefName::new(b"ORIG_HEAD")?;
    let prior = if current.is_none() { refs.read(original)? } else { None };
    let staged = |snapshot: &Snapshot<H>| -> Result<Vec<Vec<u8>>> {
        if let Some(id) = head {
            let tree = revision::tree(&objects, id, &mut Vec::new())?;
            return fori_diff::merge::staged_paths(&Store(&objects), tree, &snapshot.index);
        }
        if snapshot.index.slots().next().is_some() {
            return Err(Error::unsupported("am on nonempty unborn index"));
        }
        Ok(Vec::new())
    };
    let mut dirty = Vec::new();
    let initial_index;
    if let Some(state) = &mut current {
        if !matches!(opts.action, Action::Start | Action::Show(_)) {
            state.bind()?;
        }
        if opts.action == Action::Skip && state.skippable()? || opts.action == Action::Abort && state.safe(head)? {
            check_rewind_locks(ctx)?;
        }
        if state.interrupted() {
            let safety = state.safe(head)?;
            if opts.action != Action::Quit {
                if !safety {
                    return Err(Error::invalid("HEAD changed after interrupted am"));
                }
                if !staged(&Snapshot::<H>::read(&ctx.repo.layout.index_file)?)?.is_empty() {
                    return Err(Error::invalid("dirty index after interrupted am"));
                }
            }
        }
        // Read-only display and journal retirement do not otherwise open the index.
        if matches!(opts.action, Action::Abort | Action::Quit | Action::Show(_))
            && ctx.repo.config.boolean("index.sparse", false)?
            && let Ok(base) = Snapshot::<H>::read_for_lookup(&ctx.repo.layout.index_file)
        {
            sparse_advice(ctx, &base)?;
        }
        match opts.action {
            Action::Start => return Err(Error::invalid("previous am session still in progress")),
            Action::Show(diff) => {
                let data = if diff { state.patch()? } else { state.raw(state.next)? };
                ctx.out.write_all(&data).map_err(output_error)?;
                return Ok(ExitStatus::Success);
            }
            Action::Abort | Action::Quit => {
                let _guard = State::lock(ctx, Some(state))?;
                if opts.action == Action::Abort {
                    let current_head = refs.resolve(RefName::new(b"HEAD")?)?;
                    if current_head.id != head || current_head.name != resolved.name {
                        return Err(Error::invalid("HEAD changed while preparing am"));
                    }
                }
                if opts.action == Action::Abort && state.safe(head)? {
                    if state.interrupted() && !staged(&Snapshot::<H>::read(&ctx.repo.layout.index_file)?)?.is_empty() {
                        return Err(Error::invalid("dirty index after interrupted am"));
                    }
                    let name = RefName::new(b"ORIG_HEAD")?;
                    let prior = refs.read(name)?;
                    let original = refs.resolve(name)?.id;
                    if original.is_none() != state.unborn() || state.last == 0 && original != head {
                        return Err(Error::invalid("am original head is inconsistent"));
                    }
                    let committer = ctx.repo.config.committer()?;
                    refs::log_policy(ctx)?;
                    let restored = restore(ctx, &objects, &*refs, head, &resolved.name, original, state)?;
                    if let Some(before) = head {
                        let edit = Edit {
                            name: RefName::new(b"HEAD")?,
                            expected: Expected::Id(before),
                            change: original.map_or(Change::Delete, Change::Set),
                            follow: Follow::Dereference,
                            message: b"am --abort",
                        };
                        publish_head(ctx, refs.as_ref(), state, &resolved.name, edit, &committer, || {
                            state.check_snapshot(ctx, &restored)?;
                            state.verify()?;
                            if refs.read(name)? != prior || refs.resolve(name)?.id != original {
                                return Err(Error::invalid("ORIG_HEAD changed during am abort"));
                            }
                            Ok(())
                        })?;
                    }
                } else if opts.action == Action::Abort && state.interrupted() {
                    return Err(Error::invalid("state changed while preparing interrupted am"));
                } else if opts.action == Action::Abort && !state.dirty_index()? {
                    eprintln!(
                        "warning: am state no longer matches HEAD or the index; not rewinding. Check 'git status'."
                    );
                }
                current.ok_or_else(|| Error::invalid("am state"))?.finish()?;
                return Ok(ExitStatus::Success);
            }
            Action::Continue | Action::AllowEmpty | Action::Skip | Action::Retry => config(ctx)?,
        }
        if !state.safe(head)? && !(opts.action == Action::Skip && state.skippable()?) {
            return Err(Error::unsupported("am after moving HEAD"));
        }
        let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        if opts.action != Action::Skip && snapshot.index.conflicts().next().is_some() {
            ctx.line(b"You still have unmerged paths in your index.\nYou should 'git add' each file with resolved conflicts to mark them as such.")?;
            return Ok(ExitStatus::Fatal);
        }
        if opts.action == Action::Continue
            && state.next > 1
            && let Some(original) = refs.resolve(RefName::new(b"ORIG_HEAD")?)?.id
            && head != Some(original)
            && fori_diff::merge::staged_paths(
                &Store(&objects),
                revision::tree(&objects, original, &mut Vec::new())?,
                &snapshot.index,
            )?
            .is_empty()
        {
            return Err(Error::invalid("index matches the original tree; check for an interrupted 'git am --abort'"));
        }
        if opts.action == Action::Retry && !staged(&snapshot)?.is_empty() {
            return Err(Error::invalid("Dirty index: cannot retry patches"));
        }
        initial_index = snapshot;
        // Git reloads persisted options after the current letter. Date and
        // empty policies are invocation-only, including a resume invocation.
        saved.committer_date = opts.committer_date;
        saved.ignore_date = opts.ignore_date;
        saved.empty = opts.empty;
        let mut budget = crate::bounded::Budget::new(MAIL_BYTES);
        // Skip advances before replay. A truncated next advances from zero
        // to the first real letter, without reading a fictitious 0000.
        for n in state.next.max(1)..=state.last {
            let raw = state.raw(n)?;
            budget.charge(raw.len())?;
            if opts.action != Action::Skip || n != state.next {
                raw_letters.push(raw);
            }
        }
    } else {
        if opts.action != Action::Start {
            return Err(Error::invalid("Resolve operation not in progress, we are not resuming."));
        }
        // Refuse known hook, configuration and index limitations before
        // consuming a piped mbox. Resumes may have staged resolutions.
        config(ctx)?;
        initial_index = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        dirty = staged(&initial_index)?;
        let Some(input) = input(ctx, &opts)? else {
            eprintln!("Patch format detection failed.");
            return Ok(ExitStatus::Fatal);
        };
        raw_letters = input;
    }
    // Validate every supported operation before publication, but report invalid
    // mail only when its turn arrives, with the raw series available for abort.
    let mut letters = Vec::new();
    let mut invalid = None;
    let series = if current.is_some() { &saved } else { &opts };
    for (n, raw) in raw_letters.iter().enumerate() {
        let mut letter = match Letter::parse(raw, series, &ctx.repo.config) {
            Ok(letter) => letter,
            Err(e) if matches!(e.reason(), Reason::Invalid(_)) => {
                invalid = Some(e);
                break;
            }
            Err(e) => return Err(e),
        };
        if n == 0
            && opts.action != Action::Skip
            && let Some(state) = &current
        {
            state.resume(&mut letter)?;
            if letter.message.contains(&0) {
                return Err(Error::invalid("a NUL byte in commit log message not allowed"));
            }
            if opts.explicit_sign && opts.signoff {
                letter.signoff(&ctx.repo.config)?;
            }
        }
        letters.push(letter);
    }
    let mut steps = Vec::new();
    let mut preflight = crate::apply::MailSeries {
        after_skip: opts.action == Action::Skip,
        interactive: opts.interactive,
        dirty: !dirty.is_empty(),
        ..Default::default()
    };
    for (n, letter) in letters.iter().enumerate() {
        let retry = n == 0 && opts.action == Action::Retry;
        let patch = if n == 0 && matches!(opts.action, Action::Continue | Action::AllowEmpty) {
            Step::Resume
        } else if letter.author.as_ref().is_some_and(|a| a.starts_with(b"Mail System Internal Data <")) {
            Step::FolderMetadata
        } else if letter.info.invalid_subject {
            Step::Empty
        } else if letter.info.patch.is_empty() {
            match opts.empty {
                b"drop" => Step::DropEmpty,
                b"keep" => Step::KeepEmpty,
                _ => Step::Empty,
            }
        } else {
            let options = if retry { &opts } else { series };
            Step::Patch(Box::new(MailPatch::for_am::<H>(
                ctx,
                &letter.info.patch,
                options.three.unwrap_or(three),
                &options.apply,
                n == 0 && opts.action != Action::Skip,
                &mut preflight,
            )?))
        };
        steps.push((letter, patch));
    }
    let record_resolution =
        matches!(opts.action, Action::Continue | Action::AllowEmpty) && crate::rerere::enabled(ctx)?;
    let upkeep = crate::commit::Auto::settings(ctx)?;
    let no_journal = || {
        let journal = sequence::Apply::at(ctx);
        if !journal.path().symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
            return Err(Error::invalid("am session appeared while reading mail"));
        }
        Ok(())
    };
    let check_start = || {
        if current.is_none() {
            if refs.read(original)? != prior {
                return Err(Error::invalid("ORIG_HEAD changed while preparing am"));
            }
            no_journal()?;
        }
        Ok(())
    };
    check_start()?;
    let guard = State::lock(ctx, current.as_ref())?;
    let current_head = refs.resolve(RefName::new(b"HEAD")?)?;
    if current_head.id != head || current_head.name != resolved.name {
        return Err(Error::invalid("HEAD changed while preparing am"));
    }
    // Reading a piped series can block while another client stages unrelated files.
    if !initial_index.unchanged(&ctx.repo.layout.index_file) {
        return Err(Error::invalid("index changed while preparing am"));
    }
    check_start()?;
    let collapsed = initial_index.index.has_sparse_directories();
    sparse_advice(ctx, &initial_index)?;
    let refreshed = if current.is_none() && head.is_none() && raw_letters.is_empty() && initial_index.metadata.is_none()
    {
        let mut updates = Updates::for_image(&initial_index);
        updates.force_write = true;
        LockedIndex::after_preflight(ctx, initial_index)?.check(ctx, updates)?.publish(ctx)?;
        true
    } else if current.is_none() && dirty.is_empty() {
        crate::apply::refresh_sparse_mail(ctx, initial_index, &objects)?
    } else {
        drop(initial_index);
        false
    };
    if refreshed {
        // Publication may have run a post-index-change hook.
        dirty = staged(&Snapshot::<H>::read(&ctx.repo.layout.index_file)?)?;
    }
    if current.is_none() && (refreshed || ctx.repo.config.boolean("core.sparsecheckout", false)?) {
        let tip = refs.resolve(RefName::new(b"HEAD")?)?;
        if tip.id != head || tip.name != resolved.name {
            return Err(Error::invalid("HEAD changed while refreshing am"));
        }
    }
    if let Some(state) = current.as_ref().filter(|state| state.interrupted())
        && (!state.safe(head)? || !staged(&Snapshot::<H>::read(&ctx.repo.layout.index_file)?)?.is_empty())
    {
        return Err(Error::invalid("state changed while preparing interrupted am"));
    }
    if let Some(state) = &current
        && opts.action != Action::Skip
        && !collapsed
    {
        // Sparse mail validates content after expansion; a full scan rejects materialized directories.
        let before = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let result = refresh(ctx, &objects);
        state.check_snapshot(ctx, &before)?;
        result?;
    }
    if record_resolution {
        crate::rerere::record::<H>(ctx)?;
    }
    let finish = |ctx: &mut Context<'_>, status| {
        drop(guard);
        if status == ExitStatus::Success
            && let Some(auto) = upkeep
        {
            auto.notify::<H>(ctx, opts.quiet);
        }
        Ok(status)
    };
    let state = if let Some(state) = current {
        state
    } else {
        let original = Edit {
            name: original,
            expected: match &prior {
                Some(fori_refs::Target::Direct(id, _)) => Expected::Direct(*id),
                Some(fori_refs::Target::Symbolic(name)) => Expected::Symbolic(RefName::new(name)?),
                None => Expected::Missing,
            },
            change: head.map_or(Change::Delete, Change::Set),
            follow: Follow::NoDeref,
            message: b"",
        };
        if let Some(edit) = rebase_reset(ctx, refs.as_ref())? {
            let before = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
            refs::publish(ctx, refs.as_ref(), &[edit], false)?;
            check_start()?;
            let tip = refs.resolve(RefName::new(b"HEAD")?)?;
            if tip.id != head || tip.name != resolved.name || !same_index(ctx, &before.index)? {
                return Err(Error::invalid("repository changed while preparing am"));
            }
        }
        // An empty series has no recoverable first letter. Never publish invalid counters.
        if raw_letters.is_empty() && dirty.is_empty() {
            refs::publish_with(ctx, refs.as_ref(), &[original], false, no_journal)?;
            return finish(ctx, ExitStatus::Success);
        }
        let before = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let state = State::begin(ctx, refs.as_ref(), head, &raw_letters, &opts, three, original)?;
        if !dirty.is_empty() {
            sequence::Apply::save(ctx, "dirtyindex", b"t\n")?;
            return Err(Error::invalid(format!(
                "Dirty index: cannot apply patches (dirty: {})",
                String::from_utf8_lossy(&dirty.join(&b' '))
            )));
        }
        state.check_snapshot(ctx, &before)?;
        state
    };
    let session = Session {
        state,
        head,
        branch: &resolved.name,
        objects: &objects,
        refs: refs.as_ref(),
        work_dir_advice,
        conflict_advice,
        verify: !opts.no_verify,
    };
    let status = session.play(ctx, steps, &opts, invalid).map_err(|e| match e.reason() {
        Reason::Unsupported(_) => Error::invalid("repository changed during am"),
        _ => e,
    })?;
    finish(ctx, status)
}
fn refresh<H: HashKind>(ctx: &Context<'_>, objects: &ObjectStore<H>) -> Result<()> {
    if let Some(path) = sequence::refresh_replay(ctx, objects)? {
        return Err(Reason::Locked(path).into());
    }
    Ok(())
}

const MERGE_FILES: [&str; 5] = ["MERGE_RR", "MERGE_HEAD", "MERGE_LABELS", "MERGE_MSG", "MERGE_MODE"];

fn check_rewind_locks(ctx: &Context<'_>) -> Result<()> {
    let layout = &ctx.repo.layout;
    let auto = (layout.ref_storage == fori_repo::RefStorage::Files).then_some("AUTO_MERGE");
    crate::sequence::check_locks(
        MERGE_FILES.into_iter().chain(auto).map(|name| layout.git_dir.join(name).with_added_extension("lock")),
    )
}

// A skip only restores paths. Unlike reset, neither operation replaces
// ORIG_HEAD or removes another sequencer's state.
fn restore<H: HashKind>(
    ctx: &Context<'_>,
    objects: &ObjectStore<H>,
    refs: &dyn RefStore<H>,
    head: Option<Id<H>>,
    branch: &[u8],
    target: Option<Id<H>>,
    state: &State,
) -> Result<Snapshot<H>> {
    let original = RefName::new(b"ORIG_HEAD")?;
    let prior = refs.read(original)?;
    let auto = RefName::new(b"AUTO_MERGE")?;
    let merge = refs.read(auto)?;
    let expected = match &merge {
        Some(fori_refs::Target::Direct(id, _)) => Expected::Direct(*id),
        Some(fori_refs::Target::Symbolic(_)) => return Err(Error::invalid("unexpected symbolic AUTO_MERGE")),
        None => Expected::Missing,
    };
    let notify = transaction_hook(ctx)?;
    let dir = &ctx.repo.layout.git_dir;
    check_rewind_locks(ctx)?;
    let markers =
        || MERGE_FILES.iter().map(|name| crate::prune_packed::Stamp::get(&dir.join(name))).collect::<Result<Vec<_>>>();
    let saved = markers()?;
    let tree = match target {
        Some(id) => revision::tree(objects, id, &mut Vec::new())?,
        None => fori_core::hash_object(ObjectKind::Tree, b"")?,
    };
    let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    let verify = |expected: Option<&fori_refs::Target<H>>, cleared: bool| {
        let current = refs.resolve(RefName::new(b"HEAD")?)?;
        if current.id != head
            || current.name != branch
            || refs.read(original)? != prior
            || head != target && refs.resolve(original)?.id != target
        {
            return Err(Error::invalid("HEAD changed while restoring am"));
        }
        state.verify()?;
        let files = markers()?;
        let changed = if cleared { files.iter().any(Option::is_some) } else { files != saved };
        if changed || refs.read(auto)?.as_ref() != expected {
            return Err(Error::invalid("merge state changed while restoring am"));
        }
        Ok(())
    };
    let finish = |restored: Snapshot<H>| {
        let check = |expected, cleared| {
            state.check_snapshot(ctx, &restored)?;
            verify(expected, cleared)
        };
        // Git's sequencer cleanup clears AUTO_MERGE before the merge files;
        // the subsequent merge cleanup issues a second, observable deletion.
        let mut remaining = merge.as_ref();
        if notify {
            check(remaining, false)?;
            let edit = Edit { name: auto, expected, change: Change::Delete, follow: Follow::NoDeref, message: b"" };
            let result = refs::publish_with(ctx, refs, &[edit], false, || check(remaining, false));
            state.check_snapshot(ctx, &restored)?;
            result?;
            remaining = None;
        }
        let result = sequence::finish_merge_checked(ctx, refs, || check(remaining, false), || check(remaining, true));
        // A veto or a committed cleanup hook can also leave new staging.
        state.check_snapshot(ctx, &restored)?;
        result?;
        verify(None, true)?;
        Ok(restored)
    };
    let clean_sparse = if let Some(id) = head
        && snapshot.index.extension(b"sdir").is_some()
        && snapshot.index.extension(b"REUC").is_none()
        && snapshot.index.conflicts().next().is_none()
    {
        let current = if head == target { tree } else { revision::tree(objects, id, &mut Vec::new())? };
        fori_diff::merge::staged_paths(&Store(objects), current, &snapshot.index)?.is_empty()
    } else {
        false
    };
    if head != target && snapshot.index.extension(b"sdir").is_some() && !clean_sparse {
        return Err(Error::unsupported("sparse am rewind with staged or unresolved paths"));
    }
    // A failed direct letter may have revealed dirty files without staging anything.
    // No tree transition is needed; never discard those edits to restore sparsity.
    if clean_sparse
        && head == target
        && let Some(rules) = snapshot.sparse_rules(ctx, true)?
    {
        let work = fori_work::checkout::Worktree::open(ctx.root()?, &ctx.repo.config)?;
        let policy = crate::working::policy(ctx)?;
        let mut dirty = Vec::new();
        for slot in snapshot.index.slots() {
            let entry = snapshot.index.entry(slot)?;
            if !entry.flags.skip_worktree
                && !rules.includes(entry.path)
                && let Some(file) = work.stat(fori_core::RepoPath::new(entry.path)?)?
                && (!entry.stat.matches(&file.stat, policy)
                    || crate::working::mode(&file, Some(entry.mode), policy)? != entry.mode)
            {
                dirty.push(slot);
            }
        }
        // Git clean_index checks the same paths on both two-tree passes.
        for _ in 0..2 {
            for &slot in &dirty {
                eprintln!(
                    "error: Path '{}' not uptodate; will not remove from working tree.",
                    String::from_utf8_lossy(snapshot.index.path(slot)?)
                );
            }
        }
        drop(LockedIndex::reserve(ctx, &snapshot)?);
        return finish(snapshot);
    }
    // Git clean_index writes an intermediate tree: conflicts reset to HEAD,
    // clean paths still staged. Do not publish an intermediate index.
    let mut pending = None;
    if snapshot.index.conflicts().next().is_some() {
        use fori_index::{Edit, Entry};
        let ours = head.map(|id| revision::tree(objects, id, &mut Vec::new())).transpose()?;
        let mut conflicts = Vec::new();
        let mut staged = false;
        fori_diff::staged(&Store(objects), ours, &snapshot.index, fori_diff::Intent::Show, |change| {
            if change.unmerged {
                conflicts.push((change.path.to_vec(), change.before));
            } else {
                staged = true;
            }
            Ok(())
        })?;
        if staged {
            let edits = conflicts
                .iter()
                .map(|(path, item)| match item {
                    Some(item) => Edit::Put(Entry {
                        path,
                        id: item.id,
                        mode: item.mode,
                        stage: 0,
                        flags: Default::default(),
                        stat: Default::default(),
                    }),
                    None => Edit::Remove(path),
                })
                .collect::<Vec<_>>();
            let plan = snapshot.index.splice(&edits, &Default::default())?;
            pending = Some(crate::stage::prepare_trees(objects, &plan)?);
        }
    }
    // A staged resolution may still match the worktree after its stat data expired.
    // A full scan rejects populated collapsed rows. With no staged resolution,
    // let the checked sparse transition inspect the paths it needs instead.
    if clean_sparse {
        if !snapshot.unchanged(&ctx.repo.layout.index_file) {
            return Err(Error::invalid("index changed while restoring am"));
        }
        drop(snapshot);
    } else {
        // A refresh hook can leave the only copy of a peer edit in the index.
        let before = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let result = sequence::refresh_snapshot(ctx, objects, snapshot);
        state.check_snapshot(ctx, &before)?;
        if let Some(path) = result?.blocked {
            return Err(Reason::Locked(path).into());
        }
    }
    if let Some(tree) = pending {
        tree.objects.commit()?;
    }
    check_rewind_locks(ctx)?;
    verify(merge.as_ref(), false)?;
    if !crate::switch::restore_saved(ctx, objects, tree, crate::switch::Operation::Merge)? {
        return Err(Error::invalid("failed to clean index"));
    }
    // The checkout can run post-index-change. Do not take its result as the baseline.
    let restored = Snapshot::<H>::read(&ctx.repo.layout.index_file).and_then(|image| {
        fori_diff::staged(&Store(objects), target.map(|_| tree), &image.index, fori_diff::Intent::Show, |_| {
            Err(Error::invalid("index changed while restoring am"))
        })?;
        Ok(image)
    });
    if restored.is_err() {
        state.mark_dirty(ctx)?;
    }
    finish(restored?)
}
enum Step<'a> {
    Resume,
    FolderMetadata,
    DropEmpty,
    KeepEmpty,
    Empty,
    Patch(Box<MailPatch<'a>>),
}
fn transaction_hook(ctx: &Context<'_>) -> Result<bool> {
    let hooks = fori_repo::Hooks::new(&ctx.repo)?;
    let event = "reference-transaction";
    Ok(hooks.configured(event)?.next().is_some() || hooks.find(event).is_some())
}

// Git clears REBASE_HEAD at setup and each advance. Only the transaction
// hooks observe an absent ref; a pre-existing ref is not ours to delete.
fn rebase_reset<H: HashKind>(ctx: &Context<'_>, refs: &dyn RefStore<H>) -> Result<Option<Edit<'static, H>>> {
    if !transaction_hook(ctx)? {
        return Ok(None);
    }
    let name = RefName::new(b"REBASE_HEAD")?;
    Ok(refs.read(name)?.is_none().then_some(Edit {
        name,
        expected: Expected::Missing,
        change: Change::Delete,
        follow: Follow::NoDeref,
        message: b"",
    }))
}

fn same_index<H: HashKind>(ctx: &Context<'_>, expected: &fori_index::Image<H>) -> Result<bool> {
    let mut after = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
    if after.index.has_sparse_directories() && !expected.has_sparse_directories() {
        after = crate::sparse_checkout::expand_snapshot(ctx, after)?.0;
    }
    let actual = &after.index;
    if expected.slots().len() != actual.slots().len() {
        return Ok(false);
    }
    for (left, right) in expected.slots().zip(actual.slots()) {
        let old = expected.entry(left)?;
        let new = actual.entry(right)?;
        if old.path != new.path
            || old.id != new.id
            || old.mode != new.mode
            || old.stage != new.stage
            || old.flags.intent_to_add != new.flags.intent_to_add
            || old.flags.skip_worktree != new.flags.skip_worktree
        {
            return Ok(false);
        }
    }
    Ok(true)
}

impl State {
    fn check_snapshot<H: HashKind>(&self, ctx: &Context<'_>, before: &Snapshot<H>) -> Result<()> {
        if before.unchanged(&ctx.repo.layout.index_file) {
            return Ok(());
        }
        self.check_index(ctx, &before.index)
    }

    fn check_index<H: HashKind>(&self, ctx: &Context<'_>, expected: &fori_index::Image<H>) -> Result<()> {
        let error = match same_index(ctx, expected) {
            Ok(true) => return Ok(()),
            Ok(false) => Error::invalid("index changed during am"),
            Err(err) => err,
        };
        self.mark_dirty(ctx)?;
        Err(error)
    }

    // Both clients must leave the peer's staged paths alone on abort.
    fn mark_dirty(&self, ctx: &Context<'_>) -> Result<()> {
        self.position()?;
        if !self.dirty_index()? {
            sequence::Apply::save(ctx, "dirtyindex", b"t\n")?;
        }
        Ok(())
    }
}

fn publish_head<H: HashKind>(
    ctx: &Context<'_>,
    refs: &dyn RefStore<H>,
    state: &State,
    branch: &[u8],
    edit: Edit<'_, H>,
    committer: &[u8],
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    // The expected ID alone also matches a different branch at the same tip.
    let edits = [edit];
    let mut update = refs::Move::checked(ctx, &edits, committer, refs::log_policy(ctx)?)?;
    let result = (|| {
        let prepared = update.prepare(refs)?;
        check()?;
        if refs.resolve(edit.name)?.name != branch {
            return Err(Error::invalid("HEAD changed during am"));
        }
        state.active()?;
        prepared.commit()
    })();
    // The committed or aborted callback can stage files too, including on veto.
    check()?;
    result
}

struct Session<'a, H: HashKind> {
    state: State,
    head: Option<Id<H>>,
    branch: &'a [u8],
    objects: &'a ObjectStore<H>,
    refs: &'a dyn RefStore<H>,
    work_dir_advice: bool,
    conflict_advice: bool,
    verify: bool,
}
impl<H: HashKind> Session<'_, H> {
    fn advise(&self, ctx: &Context<'_>, empty: bool) {
        // Git builtin/am.c:die_user_resolve and am_run.
        if self.work_dir_advice && !empty {
            eprintln!("hint: Use 'git am --show-current-patch=diff' to see the failed patch");
        }
        if self.conflict_advice {
            eprintln!("hint: When you have resolved this problem, run \"git am --continue\".");
            eprintln!("hint: If you prefer to skip this patch, run \"git am --skip\" instead.");
            if self.work_dir_advice && empty {
                eprintln!("hint: To record the empty patch as an empty commit, run \"git am --allow-empty\".");
            }
            eprintln!("hint: To restore the original branch and stop patching, run \"git am --abort\".");
            if ctx.repo.config.get("advice.mergeconflict").is_none() {
                eprintln!("hint: Disable this message with \"git config set --global advice.mergeConflict false\"");
            }
        }
    }
    fn check_head(&self) -> Result<()> {
        let current = self.refs.resolve(RefName::new(b"HEAD")?)?;
        if current.id != self.head || current.name != self.branch {
            return Err(Error::invalid("HEAD changed during am"));
        }
        Ok(())
    }

    // Do not hold index.lock across human input or a child process.
    fn pause<T>(
        &mut self,
        ctx: &mut Context<'_>,
        editing: bool,
        wait: impl FnOnce(&mut Context<'_>) -> Result<T>,
    ) -> Result<T> {
        self.check_head()?;
        self.state.active()?;
        let before = self.state.checkpoint(editing)?;
        let index = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let result = wait(ctx);
        // Protect peer staging on abort even when the same hook edited the patch.
        self.state.check_snapshot(ctx, &index)?;
        if self.state.checkpoint(editing)? != before {
            return Err(Error::invalid("mail state changed during am"));
        }
        if editing {
            self.state.edited()?;
        }
        self.state.active()?;
        self.check_head()?;
        result
    }

    fn hook(&mut self, ctx: &mut Context<'_>, event: Hook<'_>, name: &str) -> Result<Outcome> {
        let hooks = fori_repo::Hooks::new(&ctx.repo)?;
        if hooks.configured(name)?.next().is_none() && hooks.find(name).is_none() {
            return Ok(Outcome::Absent);
        }
        self.pause(ctx, matches!(event, Hook::ApplyPatchMessage(_)), |ctx| ctx.hook(event))
    }

    fn prompt(
        &mut self,
        ctx: &mut Context<'_>,
        message: &mut std::borrow::Cow<'_, [u8]>,
        interactive: &mut bool,
    ) -> Result<bool> {
        use std::{
            io::{BufRead, Read},
            os::unix::ffi::OsStringExt,
        };
        while *interactive {
            let mut reply = Vec::new();
            self.pause(ctx, false, |ctx| {
                ctx.line(b"Commit Body is:\n--------------------------")?;
                ctx.out.write_all(message).map_err(output_error)?;
                ctx.line(b"--------------------------")?;
                ctx.out.write_all(b"Apply? [y]es/[n]o/[e]dit/[v]iew patch/[a]ccept all: ").map_err(output_error)?;
                ctx.out.flush().map_err(output_error)?;
                std::io::stdin()
                    .lock()
                    .take(63)
                    .read_until(b'\n', &mut reply)
                    .map_err(|e| Error::io("read", "stdin", e))
            })?;
            match reply.first().map(u8::to_ascii_lowercase) {
                None => return Err(Error::invalid("unable to read from stdin; aborting")),
                Some(b'y') => return Ok(true),
                Some(b'n') => return Ok(false),
                Some(b'a') => *interactive = false,
                Some(b'v') => ctx.out.write_all(&self.state.patch()?).map_err(output_error)?,
                Some(b'e') => {
                    let editor = crate::var::editor(&ctx.repo.config)
                        .ok_or_else(|| Error::invalid("Terminal is dumb, but EDITOR unset"))?;
                    let path = ctx.repo.layout.git_dir.join("rebase-apply/final-commit");
                    self.pause(ctx, true, |ctx| {
                        crate::config::editor::launch(OsString::from_vec(editor), ctx.root()?, &path, Some(ctx))
                    })?;
                    let edited = self.state.final_message()?;
                    if edited.contains(&0) {
                        return Err(Error::invalid("a NUL byte in commit log message not allowed"));
                    }
                    *message = std::borrow::Cow::Owned(edited);
                }
                _ => (),
            }
        }
        Ok(true)
    }
    fn advance(&mut self, ctx: &Context<'_>) -> Result<()> {
        if let Some(edit) = rebase_reset(ctx, self.refs)? {
            // Skips can lack the author and message required by an editor checkpoint.
            self.check_head()?;
            self.state.active()?;
            let before = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
            let result = refs::publish(ctx, self.refs, &[edit], false);
            self.state.check_snapshot(ctx, &before)?;
            self.check_head()?;
            result?;
        }
        self.state.advance(ctx, self.head)
    }
    fn play(
        mut self,
        ctx: &mut Context<'_>,
        steps: Vec<(&Letter, Step<'_>)>,
        opts: &Options<'_>,
        invalid: Option<Error>,
    ) -> Result<ExitStatus> {
        if opts.action == Action::Skip {
            restore(ctx, self.objects, self.refs, self.head, self.branch, self.head, &self.state)?;
            if self.state.last != 0 {
                self.advance(ctx)?;
            }
        }
        let mut interactive = opts.interactive;
        for (i, (letter, patch)) in steps.into_iter().enumerate() {
            let quiet = if i == 0 && opts.action != Action::Skip { opts.quiet } else { self.state.quiet };
            let mut message = std::borrow::Cow::Borrowed(letter.message.as_slice());
            let resume = matches!(patch, Step::Resume);
            // A successful direct apply (e.g. an already-set executable bit)
            // still records the letter. Only a manual resolution needs a change.
            let keep_empty = !resume || opts.action == Action::AllowEmpty && letter.info.patch.is_empty();
            if !resume && !matches!(patch, Step::FolderMetadata) {
                self.state.prepare(ctx, letter)?;
                if !self.prompt(ctx, &mut message, &mut interactive)? {
                    self.advance(ctx)?;
                    continue;
                }
            }
            let patch = match patch {
                Step::FolderMetadata => {
                    self.advance(ctx)?;
                    continue;
                }
                Step::DropEmpty => {
                    if !quiet {
                        ctx.line(&[b"Skipping: ".as_slice(), letter.subject()].concat())?;
                    }
                    self.advance(ctx)?;
                    continue;
                }
                Step::KeepEmpty => None,
                Step::Empty => {
                    ctx.line(b"Patch is empty.")?;
                    self.advise(ctx, true);
                    return Ok(ExitStatus::Fatal);
                }
                Step::Resume => None,
                Step::Patch(patch) => Some(patch),
            };
            if let Some(patch) = patch {
                if self.verify {
                    let path = ctx.repo.layout.git_dir.join("rebase-apply/final-commit");
                    let arg = path.strip_prefix(ctx.root()?).unwrap_or(&path);
                    match self.hook(ctx, Hook::ApplyPatchMessage(arg.as_os_str()), "applypatch-msg")? {
                        Outcome::Veto => return Ok(ExitStatus::Failure),
                        Outcome::Passed => message = std::borrow::Cow::Owned(self.state.final_message()?),
                        Outcome::Absent => (),
                    }
                }
                let subject = message.split(|&b| b == b'\n').next().unwrap_or_default();
                if !quiet {
                    ctx.line(&[b"Applying: ".as_slice(), subject].concat())?;
                }
                let status = match patch.apply_mail::<H>(ctx, subject, |image| self.state.check_index(ctx, image))? {
                    MailResult::Direct(status) => status,
                    MailResult::ThreeWay(status, progress) => {
                        if let Some(stamp) = progress.merge_index {
                            self.state.merge_index(stamp)?;
                        }
                        progress.report(ctx, subject, status, quiet)?;
                        // A successful three-way fallback can produce exactly
                        // HEAD. Skip only this case, before commit hooks; an
                        // empty user resolution still needs explicit action.
                        if status == ExitStatus::Success
                            && let Some(id) = self.head
                        {
                            let snapshot = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
                            let tree = revision::tree(self.objects, id, &mut Vec::new())?;
                            if fori_diff::merge::staged_paths(&Store(self.objects), tree, &snapshot.index)?.is_empty() {
                                sequence::auto_merge(ctx, self.objects, tree, None)?;
                                if !quiet {
                                    ctx.line(b"No changes -- Patch already applied.")?;
                                }
                                self.advance(ctx)?;
                                continue;
                            }
                        }
                        status
                    }
                };
                if status != ExitStatus::Success {
                    let failed = format!("Patch failed at {:04} ", self.state.next);
                    ctx.line(&[failed.as_bytes(), subject].concat())?;
                    self.advise(ctx, false);
                    return Ok(ExitStatus::Fatal);
                }
            } else if !quiet {
                let label: &[u8] = if opts.action != Action::AllowEmpty && letter.info.patch.is_empty() {
                    b"Creating an empty commit: "
                } else {
                    b"Applying: "
                };
                ctx.line(&[label, letter.subject()].concat())?;
            }
            if resume && !self.prompt(ctx, &mut message, &mut interactive)? {
                self.advance(ctx)?;
                if self.state.next <= self.state.last {
                    return Err(Error::invalid("Dirty index: cannot apply patches"));
                }
                continue;
            }
            if self.verify && self.hook(ctx, Hook::PreApplyPatch, "pre-applypatch")? == Outcome::Veto {
                return Ok(ExitStatus::Failure);
            }
            let signing = opts.signing.as_deref();
            self.record(ctx, letter, &message, keep_empty, opts.action == Action::AllowEmpty && i == 0, signing)?;
            self.hook(ctx, Hook::PostApplyPatch, "post-applypatch")?;
            self.advance(ctx)?;
        }
        if let Some(error) = invalid {
            return Err(error);
        }
        self.state.finish()?;
        Ok(ExitStatus::Success)
    }
    fn record(
        &mut self,
        ctx: &mut Context<'_>,
        letter: &Letter,
        body: &[u8],
        keep_empty: bool,
        allow_empty: bool,
        signing: Option<&[u8]>,
    ) -> Result<()> {
        let before = Snapshot::<H>::read(&ctx.repo.layout.index_file)?;
        let locked = LockedIndex::<H>::take(ctx)?;
        self.state.check_snapshot(ctx, &before)?;
        if locked.base().index.conflicts().next().is_some() {
            return Err(Error::invalid("unmerged paths"));
        }
        let updates = Updates::for_image(locked.base());
        let mut checked = locked.check(ctx, updates)?;
        let tree = checked.tree(ctx, self.objects)?;
        let refreshed = checked.refresh(ctx);
        self.state.check_snapshot(ctx, &before)?;
        refreshed?;
        if let Some(head) = self.head
            && revision::tree(self.objects, head, &mut Vec::new())? == tree
        {
            if !keep_empty {
                return Err(Error::invalid("No changes - did you forget to use 'git add'?"));
            }
            if allow_empty {
                ctx.line(b"No changes - recorded it as an empty commit.")?;
            }
        }
        let author = letter.author.as_deref().ok_or_else(|| Error::invalid("empty ident name (for <>) not allowed"))?;
        let mut committer = ctx.repo.config.committer()?;
        if letter.committer_date {
            let date = crate::pretty::Person::parse(author, b"").date;
            committer.truncate(committer.len() - crate::pretty::Person::parse(&committer, b"").date.len());
            committer.extend_from_slice(date);
        }
        if body.contains(&0) {
            eprintln!("error: a NUL byte in commit log message not allowed.");
            return Err(Error::invalid("failed to write commit object"));
        }
        let encoding = ctx.repo.config.get("i18n.commitencoding").filter(|s| mail::latin1(s));
        let mut bytes = fori_history::Commit::prefix(tree, self.head.iter().copied(), author, &committer);
        if let Some(label) = encoding {
            bytes.extend_from_slice(b"\nencoding ");
            bytes.extend_from_slice(label);
        }
        bytes.extend_from_slice(b"\n\n");
        bytes.extend_from_slice(body);
        if encoding.is_none() {
            crate::commit::repair_utf8(&mut bytes);
        }
        if let Some(key) = signing {
            crate::sequence::sign::<H>(ctx, &mut bytes, key)?;
        }
        let id = self.objects.write(ObjectKind::Commit, &bytes)?;
        let message = [b"am: ".as_slice(), body.split(|&b| b == b'\n').next().unwrap_or_default()].concat();
        let edit = Edit {
            name: RefName::new(b"HEAD")?,
            expected: self.head.map_or(Expected::Missing, Expected::Id),
            change: Change::Set(id),
            follow: Follow::Dereference,
            message: &message,
        };
        publish_head(ctx, self.refs, &self.state, self.branch, edit, &committer, || {
            self.state.check_snapshot(ctx, &before)
        })?;
        self.head = Some(id);
        Ok(())
    }
}
