//! The HTTP worker is a separate process with no command dispatcher.
use super::target;
use std::{env, sync::OnceLock};

struct Curl {
    path: String,
    bare: bool,
    hide: bool,
    no_data: bool,
}

fn enabled(value: &str) -> bool {
    !["", "0", "false", "off", "no"].iter().any(|v| value.eq_ignore_ascii_case(v))
}

fn header(line: &str) -> String {
    let Some((key, value)) = line.split_once(':') else { return line.to_owned() };
    if key.eq_ignore_ascii_case("authorization") || key.eq_ignore_ascii_case("proxy-authorization") {
        let scheme = value.trim().split_once(' ').map_or("", |(scheme, _)| scheme);
        if scheme.is_empty() {
            return format!("{key}: <redacted>");
        }
        return format!("{key}: {scheme} <redacted>");
    }
    if key.eq_ignore_ascii_case("cookie") || key.eq_ignore_ascii_case("set-cookie") {
        let cookies = value
            .split(';')
            .map(|pair| match pair.trim().split_once('=') {
                Some((name, _)) => format!("{name}=<redacted>"),
                None => "<redacted>".to_owned(),
            })
            .collect::<Vec<_>>()
            .join("; ");
        return format!("{key}: {cookies}");
    }
    line.to_owned()
}

fn destination() -> Option<&'static Curl> {
    static DEST: OnceLock<Option<Curl>> = OnceLock::new();
    DEST.get_or_init(|| {
        let verbose = env::var_os("GIT_CURL_VERBOSE").is_some();
        let path =
            env::var("GIT_TRACE_CURL").ok().or_else(|| verbose.then(|| "1".to_owned())).filter(|v| enabled(v))?;
        Some(Curl {
            path,
            bare: env::var("GIT_TRACE_BARE").is_ok_and(|v| enabled(&v)),
            hide: env::var("GIT_TRACE_REDACT").map_or(true, |v| enabled(&v)),
            no_data: verbose || env::var_os("GIT_TRACE_CURL_NO_DATA").is_some(),
        })
    })
    .as_ref()
}

fn prefix(dest: &Curl) -> String {
    if dest.bare {
        String::new()
    } else {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        let sec = now.as_secs();
        format!(
            "{:02}:{:02}:{:02}.{:06} {:24}",
            sec / 3600 % 24,
            sec / 60 % 60,
            sec % 60,
            now.subsec_micros(),
            format!("curl.rs:{}", line!())
        )
    }
}

pub fn curl_info(message: &'static str) {
    if let Some(dest) = destination() {
        let line = format!("{}== Info: {message}\n", prefix(dest));
        let _ = target::publish(&dest.path, "", 0, &[line]);
    }
}

pub fn curl(outgoing: bool, headers: bool, bytes: &[u8]) {
    let Some(dest) = destination() else { return };
    if !headers && dest.no_data {
        return;
    }
    let direction = if outgoing { "=> Send" } else { "<= Recv" };
    let kind = if headers { "header" } else { "data" };
    let tag = format!("{}{direction} {kind}", prefix(dest));
    let n = bytes.len();
    let mut lines = vec![format!("{tag}, {n:010} bytes (0x{n:08x})\n")];
    if headers {
        for line in String::from_utf8_lossy(bytes).lines() {
            let line = if dest.hide { header(line) } else { line.to_owned() };
            let text = format!("{tag}: {line}");
            lines.push(format!("{}\n", text.trim_end()));
        }
    } else {
        for chunk in bytes.chunks(60) {
            let text: String =
                chunk.iter().map(|&b| if (32..128).contains(&b) { char::from(b) } else { '.' }).collect();
            lines.push(format!("{tag}: {text}\n"));
        }
    }
    let _ = target::publish(&dest.path, "", 0, &lines);
}

#[cfg(test)]
mod tests {
    use super::header;
    #[test]
    fn secrets() {
        assert_eq!(header("Authorization: Basic private"), "Authorization: Basic <redacted>");
        assert_eq!(header("proxy-authorization: private"), "proxy-authorization: <redacted>");
        assert_eq!(header("Cookie: x=one; y=two"), "Cookie: x=<redacted>; y=<redacted>");
    }
}
