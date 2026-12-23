//! `git unpack-file`. Ported from builtin/unpack-file.c.

use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::hash::ObjectId;
use crate::object::ObjectType;
use crate::object_name::repo_get_oid;
use crate::repository::{Repository, the_repository};
use crate::stdio::puts;
use crate::usage::{b, show_usage_if_asked};
use crate::wrapper::{close, git_mkstemps_mode, write_in_full};

const USAGE: &str = "git unpack-file <blob>";

fn create_temp_file(oid: &ObjectId) -> Vec<u8> {
    let Some((ObjectType::Blob, buf)) = the_repository().objects().read_object(oid) else {
        die!("unable to read blob object {}", oid);
    };
    let mut path = b".merge_file_XXXXXX".to_vec();
    let fd = git_mkstemps_mode(&mut path, 0, 0o600);
    if fd < 0 {
        die_errno!("Unable to create temporary file '{}'", b(&path));
    }
    if !write_in_full(fd, &buf) {
        die_errno!("unable to write temp-file");
    }
    close(fd);
    path
}

pub fn cmd_unpack_file(args: Vec<Vec<u8>>, _prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let r = the_repository();
    show_usage_if_asked(&args, USAGE);
    if args.len() != 2 {
        usagef!("{}", USAGE);
    }
    let Some(oid) = repo_get_oid(r, &args[1]) else { die!("Not a valid object name {}", b(&args[1])) };
    repo_config(Some(r), &mut |var, value, kvi| git_default_config(var, value, kvi));
    puts(create_temp_file(&oid));
    0
}
