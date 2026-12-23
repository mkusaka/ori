//! The client side of fetching packs. Ported from fetch-pack.c.

use crate::list_objects_filter_options::ListObjectsFilterOptions;
use crate::oid_array::OidArray;
use crate::oidset::OidSet;
use crate::protocol::ProtocolVersion;
use crate::remote::{RefList, RefPtr};
use crate::string_list::StringList;

/// `struct fetch_pack_args`
#[derive(Default)]
pub struct FetchPackArgs {
    pub uploadpack: Vec<u8>,
    pub unpacklimit: i32,
    pub depth: i32,
    pub deepen_since: Option<Vec<u8>>,
    pub deepen_not: Option<StringList>,
    pub filter_options: ListObjectsFilterOptions,
    pub server_options: Option<StringList>,
    /// If set, during packfile negotiation, fetch-pack will send "have" lines for all
    /// _include_ tips and then a subset of the _restrict_ tips.
    pub negotiation_restrict_tips: Option<OidArray>,
    pub negotiation_include_tips: Option<OidArray>,
    pub deepen_relative: bool,
    pub quiet: bool,
    pub keep_pack: bool,
    pub lock_pack: bool,
    pub use_thin_pack: bool,
    pub fetch_all: bool,
    pub stdin_refs: bool,
    pub diag_url: bool,
    pub verbose: bool,
    pub no_progress: bool,
    pub include_tag: bool,
    pub stateless_rpc: bool,
    pub check_self_contained_and_connected: bool,
    pub self_contained_and_connected: bool,
    pub cloning: bool,
    pub update_shallow: bool,
    pub reject_shallow_remote: bool,
    pub deepen: bool,
    pub refetch: bool,
    /// Indicate that the remote of this request is a promisor remote. The pack
    /// received does not need all referred-to objects to be present in the local
    /// object store, and fetch-pack will store the pack received together with a
    /// ".promisor" file indicating that the aforementioned pack is a promisor pack.
    pub from_promisor: bool,
    /// Because [`fetch_pack`] overwrites the shallow file upon a successful deepening
    /// non-clone fetch, if this struct specifies such a fetch, it needs to perform a
    /// connectivity check before deciding if a fetch is successful (and overwriting
    /// the shallow file). It sets this field if such a connectivity check was
    /// performed.
    ///
    /// This is different from `check_self_contained_and_connected` in that the former
    /// allows existing objects in the repository to satisfy connectivity needs,
    /// whereas the latter doesn't.
    pub connectivity_checked: bool,
}

pub fn fetch_pack(
    _args: &mut FetchPackArgs,
    _fd: &mut [i32; 2],
    _refs: &[RefPtr],
    _sought: &mut Vec<RefPtr>,
    _shallow: &mut OidArray,
    _pack_lockfiles: Option<&mut StringList>,
    _version: ProtocolVersion,
) -> RefList {
    die!("not ported: fetch-pack.c")
}

pub fn negotiate_using_fetch(
    _restrict_tips: Option<&OidArray>,
    _server_options: Option<&StringList>,
    _stateless_rpc: bool,
    _fd: [i32; 2],
    _acked_commits: &mut OidSet,
    _include_tips: Option<&OidArray>,
) {
    die!("not ported: fetch-pack.c")
}

pub fn report_unmatched_refs(_sought: &[RefPtr]) -> bool {
    die!("not ported: fetch-pack.c")
}

pub fn fetch_pack_fsck_objects() -> bool {
    die!("not ported: fetch-pack.c")
}

pub fn fetch_pack_fsck_config(_var: &[u8], _value: Option<&[u8]>, _msg_types: &mut Vec<u8>) -> i32 {
    die!("not ported: fetch-pack.c")
}
