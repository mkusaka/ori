//! Choosing the version of the wire protocol. Ported from protocol.c.

use crate::cstdlib::c_str;
use crate::repository::the_repository;
use crate::usage::b;
use crate::wrapper::getenv;

/// The port that IANA has assigned to git.
pub const DEFAULT_GIT_PORT: u16 = 9418;
/// `GIT_PROTOCOL_ENVIRONMENT`
pub const GIT_PROTOCOL_ENVIRONMENT: &str = "GIT_PROTOCOL";

/// `enum protocol_version`; an unknown version sorts first, as in C.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[repr(i32)]
pub enum ProtocolVersion {
    Unknown = -1,
    V0 = 0,
    V1 = 1,
    V2 = 2,
}

fn parse_protocol_version(value: &[u8]) -> ProtocolVersion {
    match value {
        b"0" => ProtocolVersion::V0,
        b"1" => ProtocolVersion::V1,
        b"2" => ProtocolVersion::V2,
        _ => ProtocolVersion::Unknown,
    }
}

/// The version that a client should ask for according to `protocol.version`.
pub fn get_protocol_version_config() -> ProtocolVersion {
    if let Some(value) = the_repository().config_get_string_tmp("protocol.version") {
        let version = parse_protocol_version(&value);
        if version == ProtocolVersion::Unknown {
            die!("unknown value for config 'protocol.version': {}", b(&value));
        }
        return version;
    }
    let git_test_k = "GIT_TEST_PROTOCOL_VERSION";
    if let Some(git_test_v) = getenv(git_test_k).filter(|v| !v.is_empty()) {
        let env = parse_protocol_version(&git_test_v);
        if env == ProtocolVersion::Unknown {
            die!(raw "unknown value for {}: {}", git_test_k, b(&git_test_v));
        }
        return env;
    }
    ProtocolVersion::V2
}

/// The version that a server should speak: the greatest one among the
/// `version` keys of `GIT_PROTOCOL`, as the most recent protocol is assumed to
/// be the most state-of-the-art.
pub fn determine_protocol_version_server() -> ProtocolVersion {
    let mut version = ProtocolVersion::V0;
    if let Some(git_protocol) = getenv(GIT_PROTOCOL_ENVIRONMENT) {
        for item in git_protocol.split(|&c| c == b':') {
            if let Some(value) = item.strip_prefix(b"version=") {
                version = version.max(parse_protocol_version(value));
            }
        }
    }
    crate::trace2::data_intmax("transfer", None, "negotiated-version", version as i64);
    version
}

/// The version that the server speaks according to its first response.
pub fn determine_protocol_version_client(server_response: &[u8]) -> ProtocolVersion {
    let Some(value) = c_str(server_response).strip_prefix(b"version ") else { return ProtocolVersion::V0 };
    let version = parse_protocol_version(value);
    if version == ProtocolVersion::Unknown {
        die!("server is speaking an unknown protocol");
    }
    if version == ProtocolVersion::V0 {
        die!("protocol error: server explicitly said version 0");
    }
    version
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_of_a_server_response() {
        assert_eq!(determine_protocol_version_client(b"version 2"), ProtocolVersion::V2);
        assert_eq!(determine_protocol_version_client(b"version 1"), ProtocolVersion::V1);
        assert_eq!(determine_protocol_version_client(b"0123 HEAD\0version 1"), ProtocolVersion::V0);
        assert!(ProtocolVersion::Unknown < ProtocolVersion::V0);
    }
}
