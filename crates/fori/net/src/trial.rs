// Opt-in HTTP trial, never enabled by the main client.
#[path = "body.rs"]
mod body;
#[path = "error.rs"]
mod error;
#[path = "http.rs"]
pub mod http;
#[path = "runtime.rs"]
pub mod runtime;
#[path = "tls.rs"]
pub mod tls;
use error::{invalid, unsupported};
use fori_net::http_settings;
