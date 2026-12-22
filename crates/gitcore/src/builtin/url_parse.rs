//! `git url-parse`. Ported from builtin/url-parse.c.

use crate::parse_options::*;
use crate::repository::Repository;
use crate::stdio::puts;
use crate::url::url_is_local_not_ssh;
use crate::urlmatch::{UrlInfo, url_parse};
use crate::usage::b;
use std::cell::RefCell;

const USAGE: &[&str] = &["git url-parse [-c <component>] [--] <url>..."];

fn parse_or_die(url: &[u8]) -> UrlInfo {
    if url_is_local_not_ssh(url) {
        if url.first() == Some(&b'/') {
            die!("'{}' is not a URL; if you meant a local repository, use 'file://{}'", b(url), b(url));
        }
        die!("'{}' is not a URL; if you meant a local repository, use a 'file://' URL with an absolute path", b(url));
    }
    url_parse(url).unwrap_or_else(|err| die!("invalid git URL '{}': {}", b(url), err))
}

type Component = fn(&UrlInfo) -> &[u8];

fn get_component_or_die(arg: &[u8]) -> Component {
    match arg {
        b"path" => |info| info.path(),
        b"host" => |info| info.host(),
        b"scheme" => |info| &info.url[..info.scheme_len],
        b"user" => |info| info.user().unwrap_or_default(),
        b"password" => |info| info.passwd().unwrap_or_default(),
        b"port" => |info| info.port(),
        _ => die!("invalid git URL component '{}'", b(arg)),
    }
}

pub fn cmd_url_parse(mut args: Vec<Vec<u8>>, prefix: Option<&'static [u8]>, _repo: Option<&'static Repository>) -> i32 {
    let component: RefCell<OptString> = RefCell::default();
    let options = [opt_string(b'c', "component", &component, "component", "which URL component to extract")];
    if parse_options(&mut args, prefix, &options, USAGE, 0) == 0 {
        usage_with_options(USAGE, &options);
    }
    drop(options);

    let selected = component.into_inner().map(|arg| get_component_or_die(&arg));
    for url in &args {
        let info = parse_or_die(url);
        if let Some(selected) = selected {
            puts(selected(&info));
        }
    }
    0
}
