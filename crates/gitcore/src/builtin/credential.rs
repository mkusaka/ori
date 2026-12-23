//! `git credential`. Ported from builtin/credential.c.

use crate::config::repo_config;
use crate::credential::{Credential, CredentialOpType};
use crate::environment::git_default_config;
use crate::repository::{Repository, the_repository};
use crate::stdio::{stdin, stdout};
use crate::usage::show_usage_if_asked;

const USAGE: &str = "git credential (fill|approve|reject)";

pub fn cmd_credential(args: Vec<Vec<u8>>, _prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let mut c = Credential::default();
    repo_config(Some(the_repository()), &mut git_default_config);
    show_usage_if_asked(&args, USAGE);
    let [_, op] = &args[..] else { usagef!("{}", USAGE) };
    if op == b"capability" {
        c.set_all_capabilities(CredentialOpType::Initial);
        c.announce_capabilities(&mut stdout());
        return 0;
    }
    if c.read(&mut stdin(), CredentialOpType::Initial) < 0 {
        die!("unable to read credential from stdin");
    }
    match &op[..] {
        b"fill" => {
            c.fill(the_repository(), false);
            c.next_state();
            c.write(&mut stdout(), CredentialOpType::Response);
        }
        b"approve" => {
            c.set_all_capabilities(CredentialOpType::Helper);
            c.approve(the_repository());
        }
        b"reject" => {
            c.set_all_capabilities(CredentialOpType::Helper);
            c.reject(the_repository());
        }
        _ => usagef!("{}", USAGE),
    }
    0
}
