//! Commands that behave like parts of the git commands of the same name.

use gitcore::commit::{get_fork_point, lookup_commit_reference_by_name};
use gitcore::ident::{apply_mailmap_to_header, split_ident_line};
use gitcore::mailmap::Mailmap;
use gitcore::object_name::{
    GET_OID_QUIETLY, INTERPRET_BRANCH_HEAD, INTERPRET_BRANCH_LOCAL, INTERPRET_BRANCH_REMOTE,
    InterpretBranchNameOptions, repo_get_oid_mb, repo_get_oid_with_flags, repo_interpret_branch_name,
};
use gitcore::repository::{Repository, the_repository};
use gitcore::usage::b;
use gitcore::{die, environment, printf, promisor_remote, setup};

pub fn open() -> (&'static Repository, Option<&'static [u8]>) {
    let r = the_repository();
    if gitcore::parse::git_env_bool("GIT_NO_LAZY_FETCH", false) {
        r.fetch_if_missing.set(false);
    }
    let prefix = setup::setup_git_directory(r);
    gitcore::config::repo_config(Some(r), &mut |k, v, ctx| environment::git_default_config(k, v, ctx));
    (r, prefix)
}

/// `rev-parse [--verify] [-q] <name>...`
pub fn cmd_rev_parse(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, prefix) = open();
    let (mut verify, mut flags) = (false, 0);
    for arg in &args[1..] {
        match arg.as_slice() {
            b"--verify" => verify = true,
            b"-q" => flags |= GET_OID_QUIETLY,
            name => match repo_get_oid_with_flags(r, name, flags) {
                Ok(oid) => printf!("{}\n", oid),
                Err(_) if verify && flags != 0 => return 1,
                Err(_) if verify => die!("Needed a single revision"),
                Err(_) => {
                    printf!("{}\n", b(name));
                    setup::verify_filename(r, prefix, name, true);
                }
            },
        }
    }
    0
}

/// `merge-base --fork-point <ref> <commit>`
pub fn cmd_fork_point(args: &mut Vec<Vec<u8>>) -> i32 {
    open();
    let commit = lookup_commit_reference_by_name(&args[2]);
    if commit.is_none() {
        die!("Not a valid object name");
    }
    match get_fork_point(&args[1], commit) {
        Some(commit) => printf!("{}\n", commit.object.oid),
        None => return 1,
    }
    0
}

/// `merge-base <a> <b>` for the name `<a>...<b>`
pub fn cmd_get_oid_mb(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    match repo_get_oid_mb(r, &args[1]) {
        Some(oid) => printf!("{}\n", oid),
        None => return 1,
    }
    0
}

/// Prints how much of a branch name is a short-hand form, and its expansion.
pub fn cmd_interpret_branch_name(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    let allowed = match args[1].as_slice() {
        b"local" => INTERPRET_BRANCH_LOCAL,
        b"remote" => INTERPRET_BRANCH_REMOTE,
        b"head" => INTERPRET_BRANCH_HEAD,
        _ => 0,
    };
    for name in &args[2..] {
        let mut buf = Vec::new();
        let options = InterpretBranchNameOptions { allowed, nonfatal_dangling_mark: false };
        let used = repo_interpret_branch_name(r, name, &mut buf, &options);
        printf!("{} {} {}\n", b(name), used, b(&buf));
    }
    0
}

/// `check-mailmap [--mailmap-file=<file> | --mailmap-blob=<blob>] <contact>...`
pub fn cmd_check_mailmap(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    let mut mailmap = Mailmap::default();
    mailmap.read(r);
    for arg in &args[1..] {
        if let Some(file) = arg.strip_prefix(b"--mailmap-file=") {
            mailmap.read_file(file, 0);
        } else if let Some(blob) = arg.strip_prefix(b"--mailmap-blob=") {
            mailmap.read_blob(r, blob);
        } else {
            let split = split_ident_line(arg);
            let (mut name, mut mail) = split.map_or((&b""[..], arg.as_slice()), |i| (i.name, i.mail));
            mailmap.map_user(&mut mail, &mut name);
            printf!("{}{}<{}>\n", b(name), if name.is_empty() { "" } else { " " }, b(mail));
        }
    }
    0
}

/// `mapped-object <object>`: like `git cat-file --use-mailmap -p` of a commit or tag
pub fn cmd_mapped_object(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    let mut mailmap = Mailmap::default();
    mailmap.read(r);
    let oid = repo_get_oid_with_flags(r, &args[1], 0).ok().unwrap();
    let (_, mut buf) = r.objects().read_object(&oid).unwrap();
    apply_mailmap_to_header(&mut buf, &[b"author ", b"committer ", b"tagger "], &mailmap);
    printf!("{}", b(&buf));
    0
}

/// `promisor-remote info`, `promisor-remote reply <info>` or `promisor-remote list`
pub fn cmd_promisor_remote(args: &mut Vec<Vec<u8>>) -> i32 {
    let (r, _) = open();
    match (args[1].as_slice(), args.get(2)) {
        (b"info", _) => printf!("{}\n", b(&promisor_remote::promisor_remote_info(r).unwrap_or_default())),
        (b"reply", Some(info)) => {
            // Fetching sends two requests, each with a reply.
            promisor_remote::promisor_remote_reply(info);
            printf!("{}\n", b(&promisor_remote::promisor_remote_reply(info).unwrap_or_default()));
        }
        (b"list", accepted) => {
            if let Some(accepted) = accepted {
                promisor_remote::mark_promisor_remotes_as_accepted(r, accepted);
            }
            if let Some(remote) = promisor_remote::repo_promisor_remote_find(r, None) {
                printf!("{} {}\n", b(&remote.name), i32::from(remote.accepted.get()));
            }
        }
        _ => die!("usage: promisor-remote (info | reply <info> | list [<accepted>])"),
    }
    0
}
