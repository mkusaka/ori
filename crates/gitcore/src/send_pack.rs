//! The client side of pushing. Ported from send-pack.c.

use crate::oid_array::OidArray;
use crate::remote::RefPtr;
use crate::repository::Repository;
use crate::string_list::StringList;

/// At least one reference has been rejected by the remote side.
pub const ERROR_SEND_PACK_BAD_REF_STATUS: i32 = 1;

/// Whether to sign a push.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum PushCert {
    #[default]
    Never,
    IfAsked,
    Always,
}

/// `struct send_pack_args`
#[derive(Default)]
pub struct SendPackArgs {
    pub url: Option<Vec<u8>>,
    pub negotiation_include: StringList,
    pub negotiation_restrict: StringList,
    pub verbose: bool,
    pub quiet: bool,
    pub porcelain: bool,
    pub progress: bool,
    pub send_mirror: bool,
    pub force_update: bool,
    pub use_thin_pack: bool,
    pub use_ofs_delta: bool,
    pub dry_run: bool,
    pub push_cert: PushCert,
    pub stateless_rpc: bool,
    pub atomic: bool,
    pub disable_bitmaps: bool,
    pub push_options: Option<StringList>,
}

pub fn send_pack(
    _r: &'static Repository,
    _args: &SendPackArgs,
    _fd: &mut [i32; 2],
    _conn_is_socket: bool,
    _remote_refs: &[RefPtr],
    _extra_have: &OidArray,
) -> i32 {
    die!("not ported: send-pack.c")
}
