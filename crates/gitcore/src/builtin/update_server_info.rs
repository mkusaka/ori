//! `git update-server-info`. Ported from builtin/update-server-info.c.

use crate::config::repo_config;
use crate::environment::git_default_config;
use crate::parse_options::*;
use crate::parse_options_cb::opt_force;
use crate::repository::{Repository, the_repository};
use crate::server_info::update_server_info;
use std::cell::Cell;

const USAGE: &[&str] = &["git update-server-info [-f | --force]"];

pub fn cmd_update_server_info(
    mut args: Vec<Vec<u8>>,
    prefix: Option<&'static [u8]>,
    _repo: Option<&'static Repository>,
) -> i32 {
    let force = Cell::new(false);
    let options = [opt_force(&force, "update the info files from scratch", 0)];

    repo_config(Some(the_repository()), &mut git_default_config);
    if parse_options(&mut args, prefix, &options, USAGE, 0) > 0 {
        usage_with_options(USAGE, &options);
    }
    i32::from(!update_server_info(the_repository(), force.get()))
}
