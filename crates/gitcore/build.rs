//! Notes the version of libcurl that the programs of `githttp` are built with,
//! for `git version --build-options`. Upstream takes `LIBCURL_VERSION` from the
//! header; `CURL_CONFIG` can name another program as for upstream's Makefile.

use std::env::var;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=CURL_CONFIG");
    println!("cargo::rerun-if-env-changed=PATH");
    let program = var("CURL_CONFIG").unwrap_or_else(|_| "curl-config".into());
    // Without it the line is left out.
    if let Ok(out) = Command::new(program).arg("--version").output()
        && let Ok(text) = String::from_utf8(out.stdout)
        && let Some(version) = text.trim().strip_prefix("libcurl ")
    {
        println!("cargo::rustc-env=ORI_LIBCURL_VERSION={version}");
    }
}
