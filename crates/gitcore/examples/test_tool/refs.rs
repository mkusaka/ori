//! t/helper/test-ref-store.c, and what the commands do that change references,
//! so that these can be compared with upstream's.

use gitcore::config::repo_config;
use gitcore::environment::{fspathcmp, git_default_config};
use gitcore::hash::ObjectId;
use gitcore::hex::get_oid_hex;
use gitcore::reflog::{ExpireReflogPolicy, REFLOG_EXPIRE_TOTAL, REFLOG_EXPIRE_UNREACH, ReflogExpireOptions};
use gitcore::refs::*;
use gitcore::repository::{RefStorageFormat, Repository, the_repository};
use gitcore::stdio::{flush_stdout, puts, stdin};
use gitcore::string_list::StringList;
use gitcore::usage::b;
use gitcore::worktree::{get_worktrees, get_worktrees_without_reading_head};
use gitcore::{die, error, pack_refs, pack_refs_opts, printf, setup, strbuf, warning};

const TRANSACTION_FLAGS: &[(&[u8], u32)] = &[
    (b"REF_NO_DEREF", REF_NO_DEREF),
    (b"REF_FORCE_CREATE_REFLOG", REF_FORCE_CREATE_REFLOG),
    (b"REF_SKIP_OID_VERIFICATION", REF_SKIP_OID_VERIFICATION),
    (b"REF_SKIP_REFNAME_VERIFICATION", REF_SKIP_REFNAME_VERIFICATION),
    (b"REF_SKIP_CREATE_REFLOG", REF_SKIP_CREATE_REFLOG),
];

fn notnull<'a>(arg: Option<&'a Vec<u8>>, name: &str) -> &'a [u8] {
    arg.unwrap_or_else(|| die!("{} required", name))
}

fn arg_flags(arg: Option<&Vec<u8>>, name: &str, defs: &[(&[u8], u32)]) -> u32 {
    let arg = notnull(arg, name);
    if arg == b"0" {
        return 0;
    }
    let mask = |name| defs.iter().find(|def| def.0 == name).map(|def| def.1);
    arg.split(|c| *c == b',')
        .fold(0, |flags, name| flags | mask(name).unwrap_or_else(|| die!("unknown flag \"{}\"", b(name))))
}

fn get_store(repo: &'static Repository, arg: Option<&Vec<u8>>) -> Refs {
    let arg = notnull(arg, "ref store");
    if arg == b"main" {
        return get_main_ref_store(repo);
    }
    if let Some(gitdir) = arg.strip_prefix(b"submodule:") {
        return repo_get_submodule_ref_store(repo, gitdir).unwrap_or_else(|| die!("no ref store"));
    }
    let Some(id) = arg.strip_prefix(b"worktree:") else { die!("unknown backend {}", b(arg)) };
    let worktrees = get_worktrees(repo);
    let wt = worktrees.iter().find(|wt| wt.id.as_deref().unwrap_or(b"main") == id);
    get_worktree_ref_store(wt.unwrap_or_else(|| die!("no such worktree: {}", b(id))))
}

fn each_ref(ref_: &Reference<'_>) -> i32 {
    printf!("{} {} 0x{:x}\n", ref_.oid, b(ref_.name), ref_.flags);
    0
}

fn each_reflog_ent(e: &ReflogEnt<'_>) -> i32 {
    let tab = if e.msg.starts_with(b"\n") { "" } else { "\t" };
    printf!("{} {} {} {} {:+05}{}{}", e.old_oid, e.new_oid, b(e.committer), e.timestamp, e.tz, tab, b(e.msg));
    0
}

fn parse_oid(repo: &'static Repository, hex: &[u8]) -> ObjectId {
    let algo = repo.hash_algo();
    get_oid_hex(hex, algo).unwrap_or_else(|| die!("cannot parse {} as {}", b(hex), algo.name()))
}

pub fn cmd_ref_store(args: &mut Vec<Vec<u8>>) -> i32 {
    let repo = the_repository();
    setup::setup_git_directory(repo);
    let mut argv = args[1..].iter();
    let refs = get_store(repo, argv.next());
    let func = argv.next().unwrap_or_else(|| die!("ref function required"));
    let mut err = Vec::new();
    match func.as_slice() {
        b"create-symref" => {
            let (refname, target) = (notnull(argv.next(), "refname"), notnull(argv.next(), "target"));
            refs.update_symref(refname, target, argv.next().map(|m| m.as_slice()))
        }
        b"delete-refs" => {
            let flags = arg_flags(argv.next(), "flags", TRANSACTION_FLAGS);
            let msg = argv.next().map(|m| m.as_slice());
            let mut refnames = StringList::new();
            for name in argv {
                refnames.append(name.as_slice());
            }
            refs.delete_refs(msg, &refnames, flags)
        }
        b"rename-ref" => {
            let (oldref, newref) = (notnull(argv.next(), "oldref"), notnull(argv.next(), "newref"));
            refs.rename_ref(oldref, newref, argv.next().map(|m| m.as_slice()))
        }
        b"for-each-ref" => {
            let prefix = notnull(argv.next(), "prefix");
            let opts = RefsForEachRefOptions { prefix: Some(prefix), trim_prefix: prefix.len(), ..Default::default() };
            refs.for_each_ref_ext(&opts, &mut each_ref)
        }
        b"for-each-ref--exclude" => {
            let prefix = Some(notnull(argv.next(), "prefix"));
            let opts = RefsForEachRefOptions { prefix, exclude_patterns: argv.as_slice(), ..Default::default() };
            refs.for_each_ref_ext(&opts, &mut each_ref)
        }
        b"resolve-ref" => {
            let refname = notnull(argv.next(), "refname");
            match refs.resolve_ref_unsafe(refname, arg_flags(argv.next(), "resolve-flags", &[])) {
                Ok(r) => {
                    printf!("{} {} 0x{:x}\n", r.oid, b(&r.name), r.flags);
                    0
                }
                Err(flags) => {
                    printf!("{} (null) 0x{:x}\n", repo.hash_algo().null_oid(), flags);
                    1
                }
            }
        }
        b"verify-ref" => {
            let ret = refs.verify_refname_available(notnull(argv.next(), "refname"), None, None, &mut err);
            if !err.is_empty() {
                puts(&err);
            }
            ret.map_or_else(|e| e as i32, |()| 0)
        }
        b"for-each-reflog" => refs.for_each_reflog(&mut |name| {
            puts(name);
            0
        }),
        b"for-each-reflog-ent" => refs.for_each_reflog_ent(notnull(argv.next(), "refname"), &mut each_reflog_ent),
        b"for-each-reflog-ent-reverse" => {
            refs.for_each_reflog_ent_reverse(notnull(argv.next(), "refname"), &mut each_reflog_ent)
        }
        b"reflog-exists" => i32::from(!refs.reflog_exists(notnull(argv.next(), "refname"))),
        b"create-reflog" => {
            let ret = refs.create_reflog(notnull(argv.next(), "refname"), &mut err);
            if !err.is_empty() {
                puts(&err);
            }
            ret
        }
        b"delete-reflog" => refs.delete_reflog(notnull(argv.next(), "refname")),
        b"delete-ref" => {
            let (msg, refname) = (notnull(argv.next(), "msg"), notnull(argv.next(), "refname"));
            let old_oid = parse_oid(repo, notnull(argv.next(), "old-sha1"));
            let flags = arg_flags(argv.next(), "flags", TRANSACTION_FLAGS);
            refs.delete_ref(Some(msg), refname, Some(&old_oid), flags)
        }
        b"update-ref" => {
            let (msg, refname) = (notnull(argv.next(), "msg"), notnull(argv.next(), "refname"));
            let (new, old) = (notnull(argv.next(), "new-sha1"), notnull(argv.next(), "old-sha1"));
            let flags = arg_flags(argv.next(), "flags", TRANSACTION_FLAGS);
            let old_oid = (!old.is_empty()).then(|| parse_oid(repo, old));
            let new_oid = parse_oid(repo, new);
            refs.update_ref(Some(msg), refname, &new_oid, old_oid.as_ref(), flags, ActionOnErr::Die)
        }
        func => die!("unknown function {}", b(func)),
    }
}

/// `git update-ref [-m <reason>] [--no-deref] [--create-reflog]
/// [--batch-updates] --stdin`, without quoting and `-z`, for full object names.
struct UpdateRef {
    repo: &'static Repository,
    msg: Option<Vec<u8>>,
    create_reflog_flag: u32,
    allow_update_failures: bool,
}

fn print_rejected_refs(r: &RejectedUpdate<'_>) {
    print_rejected(r.refname, (r.new_oid, r.new_target), (r.old_oid, r.old_target), r.err, r.details);
}

type Value<'a> = (Option<&'a ObjectId>, Option<&'a [u8]>);

fn print_rejected(refname: &[u8], new: Value<'_>, old: Value<'_>, err: RefTransactionError, details: &[u8]) {
    if !details.is_empty() {
        error!("{}", b(details));
    }
    let value = |(oid, target): Value<'_>| match oid {
        Some(oid) => oid.to_string().into_bytes(),
        None => target.unwrap_or(b"(null)").to_vec(),
    };
    printf!("rejected {} {} {} {}\n", b(refname), b(&value(new)), b(&value(old)), err.msg());
}

impl UpdateRef {
    fn oid(&self, command: &str, refname: &[u8], which: &str, arg: &[u8]) -> ObjectId {
        get_oid_hex(arg, self.repo.hash_algo())
            .unwrap_or_else(|| die!("{} {}: invalid <{}-oid>: {}", command, b(refname), which, b(arg)))
    }

    fn queue(&self, transaction: &mut RefTransaction, words: &[&[u8]], mut flags: u32) {
        let mut err = Vec::new();
        let [command, refname, args @ ..] = words else { die!("missing <ref>") };
        if !check_refname_format(refname, REFNAME_ALLOW_ONELEVEL) {
            die!("invalid ref format: {}", b(refname));
        }
        let msg = self.msg.as_deref();
        let null = self.repo.hash_algo().null_oid();
        let command = std::str::from_utf8(command).unwrap();
        let old_oid = |i: usize| args.get(i).map(|arg| self.oid(command, refname, "old", arg));
        let new_oid = || self.oid(command, refname, "new", args.first().expect("a value"));
        let update_flags = flags | self.create_reflog_flag;
        flags &= !REF_FORCE_CREATE_REFLOG;
        let ret = match command {
            "update" => {
                let (new, old) = (new_oid(), old_oid(1));
                let (new, old) = (Some(RefValue::Oid(&new)), old.as_ref().map(RefValue::Oid));
                transaction.update(refname, new, old, update_flags, msg, &mut err)
            }
            "create" => transaction.create(refname, RefValue::Oid(&new_oid()), update_flags, msg, &mut err),
            "delete" => transaction.delete(refname, old_oid(0).as_ref().map(RefValue::Oid), flags, msg, &mut err),
            "verify" => transaction.verify(refname, RefValue::Oid(&old_oid(0).unwrap_or(null)), flags, &mut err),
            "symref-update" => {
                let old_oid = (args.get(1) == Some(&&b"oid"[..])).then(|| old_oid(2).expect("a value"));
                let old = match (&old_oid, args.get(2)) {
                    (Some(oid), _) => Some(RefValue::Oid(oid)),
                    (None, target) => target.map(|t| RefValue::Target(t)),
                };
                transaction.update(refname, Some(RefValue::Target(args[0])), old, update_flags, msg, &mut err)
            }
            "symref-create" => transaction.create(refname, RefValue::Target(args[0]), update_flags, msg, &mut err),
            "symref-delete" => {
                transaction.delete(refname, args.first().map(|t| RefValue::Target(t)), flags, msg, &mut err)
            }
            "symref-verify" => {
                let old = args.first().map_or(RefValue::Oid(&null), |t| RefValue::Target(t));
                transaction.verify(refname, old, flags, &mut err)
            }
            _ => die!("unknown command: {}", command),
        };
        match ret {
            Ok(()) => {}
            Err(e) if e != RefTransactionError::Generic && self.allow_update_failures => {
                // The builtin passes the values to show the wrong way round.
                let (new, old) = match command {
                    "update" => ((Some(new_oid()), None), (old_oid(1), None)),
                    "create" => ((Some(new_oid()), None), (None, None)),
                    "symref-update" => ((None, args.get(2).copied()), (None, Some(args[0]))),
                    _ => ((None, None), (None, Some(args[0]))),
                };
                print_rejected(refname, (new.0.as_ref(), new.1), (old.0.as_ref(), old.1), e, &err);
            }
            Err(_) => die!("{}", b(&err)),
        }
    }
}

pub fn cmd_update_ref(args: &mut Vec<Vec<u8>>) -> i32 {
    let repo = the_repository();
    setup::setup_git_directory(repo);
    repo_config(Some(repo), &mut git_default_config);
    let mut cmd = UpdateRef { repo, msg: None, create_reflog_flag: 0, allow_update_failures: false };
    let mut default_flags = 0;
    let mut argv = args[1..].iter();
    while let Some(arg) = argv.next() {
        match arg.as_slice() {
            b"-m" => cmd.msg = argv.next().cloned(),
            b"--no-deref" => default_flags = REF_NO_DEREF,
            b"--create-reflog" => cmd.create_reflog_flag = REF_FORCE_CREATE_REFLOG,
            b"--batch-updates" => cmd.allow_update_failures = true,
            b"--stdin" => {}
            _ => die!("unknown argument"),
        }
    }
    let flags = if cmd.allow_update_failures { REF_TRANSACTION_ALLOW_FAILURE } else { 0 };
    let begin = || get_main_ref_store(repo).transaction_begin(flags);
    let mut transaction = Some(begin());
    let mut started = false;
    let mut update_flags = default_flags;
    let mut line = Vec::new();
    let mut err = Vec::new();
    let report_ok = |command| {
        printf!("{}: ok\n", command);
        flush_stdout();
    };
    while strbuf::getwholeline(&mut line, &mut stdin(), b'\n') {
        let words: Vec<&[u8]> = line.trim_ascii_end().split(|c| *c == b' ').collect();
        match words[0] {
            b"option" => {
                update_flags |= REF_NO_DEREF;
                continue;
            }
            b"start" => {
                transaction.get_or_insert_with(begin);
                started = true;
                report_ok("start");
            }
            b"prepare" => {
                if transaction.as_mut().expect("open").prepare(&mut err).is_err() {
                    die!("prepare: {}", b(&err));
                }
                started = true;
                report_ok("prepare");
            }
            b"abort" => {
                if transaction.take().expect("open").abort(&mut err).is_err() {
                    die!("abort: {}", b(&err));
                }
                report_ok("abort");
            }
            b"commit" => {
                let mut t = transaction.take().expect("open");
                if t.commit(&mut err).is_err() {
                    die!("commit: {}", b(&err));
                }
                t.for_each_rejected_update(print_rejected_refs);
                report_ok("commit");
            }
            _ => cmd.queue(transaction.as_mut().expect("open"), &words, update_flags),
        }
        update_flags = default_flags;
    }
    let Some(mut t) = transaction else { return 0 };
    if started {
        if t.abort(&mut err).is_err() {
            die!("{}", b(&err));
        }
    } else {
        if t.commit(&mut err).is_err() {
            die!("{}", b(&err));
        }
        t.for_each_rejected_update(print_rejected_refs);
    }
    0
}

/// `git pack-refs`
pub fn cmd_pack_refs(args: &mut Vec<Vec<u8>>) -> i32 {
    let prefix = setup::setup_git_directory(the_repository());
    let usage = concat!("git pack-refs ", pack_refs_opts!());
    pack_refs::pack_refs_core(std::mem::take(args), prefix, the_repository(), &[usage])
}

struct Reporter;

impl FsckRefReporter for Reporter {
    fn verbose(&self) -> bool {
        false
    }

    fn report_ref(&mut self, path: &[u8], id: FsckRefMsg, message: &[u8]) -> i32 {
        let name = format!("{id:?}");
        let name = name[..1].to_lowercase() + &name[1..];
        match id {
            FsckRefMsg::BadReftableTableName
            | FsckRefMsg::EmptyPackedRefsFile
            | FsckRefMsg::RefMissingNewline
            | FsckRefMsg::SymlinkRef
            | FsckRefMsg::SymrefTargetIsNotARef
            | FsckRefMsg::TrailingRefContent => {
                warning!("{}: {}: {}", b(path), name, b(message));
                0
            }
            _ => error!("{}: {}: {}", b(path), name, b(message)),
        }
    }
}

/// `git refs (migrate --ref-storage-format=<format>|verify|exists <ref>)`
pub fn cmd_refs(args: &mut Vec<Vec<u8>>) -> i32 {
    let repo = the_repository();
    setup::setup_git_directory(repo);
    match args[1].as_slice() {
        b"migrate" => {
            let mut format = None;
            let mut flags = 0;
            for arg in &args[2..] {
                match arg.as_slice() {
                    b"--dry-run" => flags |= REPO_MIGRATE_REF_STORAGE_FORMAT_DRYRUN,
                    b"--no-reflog" => flags |= REPO_MIGRATE_REF_STORAGE_FORMAT_SKIP_REFLOG,
                    arg => {
                        let name = arg.strip_prefix(b"--ref-storage-format=").or(arg.strip_prefix(b"--ref-format="));
                        format = RefStorageFormat::by_name(name.expect("a known option"));
                    }
                }
            }
            let format = format.expect("a format");
            if repo.ref_storage_format.get() == format {
                return error!("repository already uses '{}' format", format.name());
            }
            let mut err = Vec::new();
            if repo_migrate_ref_storage_format(repo, format, flags, &mut err) < 0 {
                return error!("{}", b(&err));
            }
            0
        }
        b"verify" => get_worktrees_without_reading_head(repo)
            .iter()
            .fold(0, |ret, wt| ret | get_worktree_ref_store(wt).fsck(&mut Reporter, wt)),
        b"exists" => {
            if get_main_ref_store(repo).ref_exists(&args[2]) {
                return 0;
            }
            error!("reference does not exist");
            2
        }
        _ => die!("unknown subcommand"),
    }
}

/// `git reflog (delete|expire)`
pub fn cmd_reflog(args: &mut Vec<Vec<u8>>) -> i32 {
    let repo = the_repository();
    setup::setup_git_directory(repo);
    let now = std::time::UNIX_EPOCH.elapsed().unwrap();
    let mut opts = ReflogExpireOptions::new(now.as_secs());
    let expire = args[1] == b"expire";
    if expire {
        repo_config(Some(repo), &mut |var, value, kvi| opts.config(var, value, kvi));
    }
    let (mut flags, mut verbose, mut all) = (0, false, false);
    let mut names: Vec<&[u8]> = Vec::new();
    let date = |arg: &[u8]| gitcore::date::parse_expiry_date(arg).unwrap();
    for arg in &args[2..] {
        match arg.as_slice() {
            b"--dry-run" => flags |= EXPIRE_REFLOGS_DRY_RUN,
            b"--rewrite" => flags |= EXPIRE_REFLOGS_REWRITE,
            b"--updateref" => flags |= EXPIRE_REFLOGS_UPDATE_REF,
            b"--verbose" => verbose = true,
            b"--stale-fix" => opts.stalefix = true,
            b"--all" => all = true,
            arg => {
                if let Some(arg) = arg.strip_prefix(b"--expire=") {
                    opts.explicit_expiry |= REFLOG_EXPIRE_TOTAL;
                    opts.expire_total = date(arg);
                } else if let Some(arg) = arg.strip_prefix(b"--expire-unreachable=") {
                    opts.explicit_expiry |= REFLOG_EXPIRE_UNREACH;
                    opts.expire_unreachable = date(arg);
                } else {
                    names.push(arg);
                }
            }
        }
    }
    let refs = get_main_ref_store(repo);
    let mut status = 0;
    if !expire {
        return names.iter().fold(0, |ret, name| ret | gitcore::reflog::reflog_delete(repo, name, flags, verbose));
    }
    let mut reflogs = Vec::new();
    if all {
        refs.for_each_reflog(&mut |name| {
            reflogs.push(name.to_vec());
            0
        });
    }
    for name in names {
        match repo_dwim_log(repo, name).1 {
            Some((_, name)) => reflogs.push(name),
            None => status |= error!("reflog could not be found: '{}'", b(name)),
        }
    }
    for name in reflogs {
        let mut opts = opts.clone();
        opts.set_refname(&name);
        let mut policy = ExpireReflogPolicy::new(repo, opts, flags & EXPIRE_REFLOGS_DRY_RUN != 0, verbose);
        status |= refs.reflog_expire(&name, flags, &mut policy);
    }
    status
}

/// `git worktree list --porcelain`
pub fn cmd_worktree(_: &mut Vec<Vec<u8>>) -> i32 {
    let repo = the_repository();
    setup::setup_git_directory(repo);
    let mut worktrees = get_worktrees(repo);
    worktrees[1..].sort_by(|a, b| fspathcmp(&a.path, &b.path));
    for wt in &worktrees {
        printf!("worktree {}\n", b(&wt.path));
        if wt.is_bare {
            printf!("bare\n");
        } else {
            printf!("HEAD {}\n", wt.head_oid);
            match &wt.head_ref {
                _ if wt.is_detached => printf!("detached\n"),
                Some(head_ref) => printf!("branch {}\n", b(head_ref)),
                None => {}
            }
        }
        if let Some(reason) = wt.lock_reason() {
            printf!("locked{}{}\n", if reason.is_empty() { "" } else { " " }, b(reason));
        }
        if let Some(reason) = wt.prune_reason(u64::MAX) {
            printf!("prunable {}\n", b(reason));
        }
        printf!("\n");
    }
    0
}

/// `git init -b main [args]`
pub fn cmd_init(args: &mut Vec<Vec<u8>>) -> i32 {
    gitcore::builtin::init_db::cmd_init_db(std::mem::take(args), None, None)
}
