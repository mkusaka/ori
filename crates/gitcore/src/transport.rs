//! The transports that move objects between repositories. Ported from
//! transport.c.

use crate::config::config_error_nonbool;
use crate::string_list::StringList;

/// A multi-valued option of a remote; an empty value clears the list.
pub fn parse_transport_option(var: &[u8], value: Option<&[u8]>, transport_options: &mut StringList) -> i32 {
    match value {
        None => return config_error_nonbool(var),
        Some(b"") => transport_options.clear(),
        Some(value) => {
            transport_options.append(value);
        }
    }
    0
}
