//! Session ids. Ported from trace2/tr2_sid.c.

use super::tr2_tbuf;
use crate::hash::{HashAlgo, HashCtx};
use crate::wrapper::{getenv, gethostname, setenv};
use std::sync::OnceLock;

const ENVVAR_PARENT_SID: &str = "GIT_TRACE2_PARENT_SID";

static SID: OnceLock<Vec<u8>> = OnceLock::new();

/// `<yyyymmdd>T<hhmmss>.<fraction>Z-<host>-<process>`, a valid file name of
/// fixed length. The host is `H` and the start of the SHA-1 of its name, the
/// process `P` and the lower 32 bits of its pid.
fn append_my_sid_component(sid: &mut Vec<u8>) {
    sid.extend_from_slice(tr2_tbuf::utc_datetime().as_bytes());
    sid.push(b'-');
    match gethostname() {
        None => sid.extend_from_slice(b"Localhost"),
        Some(name) => {
            sid.push(b'H');
            let mut ctx = HashCtx::new(HashAlgo::Sha1);
            ctx.update(&name);
            addf!(*sid, "{:.8}", ctx.finish().to_string());
        }
    }
    addf!(*sid, "-P{:08x}", std::process::id());
}

/// Computes the id on first use and exports it to our children.
pub fn get() -> Vec<u8> {
    SID.get_or_init(|| {
        let mut sid = getenv(ENVVAR_PARENT_SID).unwrap_or_default();
        if !sid.is_empty() {
            sid.push(b'/');
        }
        append_my_sid_component(&mut sid);
        setenv(ENVVAR_PARENT_SID, &sid);
        sid
    })
    .clone()
}

/// The number of Git processes above this one.
pub fn depth() -> usize {
    get().iter().filter(|&&c| c == b'/').count()
}
