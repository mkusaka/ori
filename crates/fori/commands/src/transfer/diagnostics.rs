//! Remote hook output is rendered on stderr, independent of push porcelain.
use fori_net::session::push::{Controls, Diagnostics};
use fori_repo::Config;
use std::io::IsTerminal;

pub(crate) fn style(config: &Config) -> Diagnostics {
    render(config, config.raw("sideband.allowcontrolcharacters"))
}

pub(super) fn fetch_style(config: &Config, url: &[u8]) -> Diagnostics {
    let target = fori_net::http_settings::Target::parse(url);
    let mut selected = config.raw("sideband.allowcontrolcharacters");
    let mut best = (0, 0, false);
    for (_, key, value) in config.entries() {
        let Some(scope) = key.strip_prefix(b"sideband.").and_then(|s| s.strip_suffix(b".allowcontrolcharacters"))
        else {
            continue;
        };
        let score = if let Some(target) = &target {
            let Some(score) = target.score(scope) else { continue };
            score
        } else if scope == url || scope == b"file://" && url.starts_with(b"file:///") {
            (0, scope.len(), false)
        } else {
            continue;
        };
        if score >= best {
            best = score;
            selected = Some(value);
        }
    }
    render(config, selected)
}

#[test]
fn fetch_controls_are_scoped_to_the_remote() {
    let mut config = Config::default();
    config
        .parse(
            fori_repo::Source { scope: fori_repo::Scope::Local, file: None },
            b"[sideband \"https://example.org/repo\"]\nallowControlCharacters = true\n",
        )
        .unwrap();
    assert!(matches!(fetch_style(&config, b"https://example.org/repo").controls, Controls::All));
    assert!(matches!(fetch_style(&config, b"https://example.org/other").controls, Controls::Colour));
}

fn render(config: &Config, selected: Option<Option<&[u8]>>) -> Diagnostics {
    let mut style = Diagnostics::default();
    if let Some(value) = selected {
        style.controls = controls(value);
    }
    let auto = std::io::stderr().is_terminal() && std::env::var_os("TERM").is_some_and(|term| term != "dumb");
    let enabled = match config.raw("color.remote").or_else(|| config.raw("color.ui")) {
        None => auto,
        Some(Some(v)) if v.eq_ignore_ascii_case(b"always") => true,
        Some(Some(v)) if v.eq_ignore_ascii_case(b"auto") => auto,
        Some(v) => auto && fori_repo::config_boolean(v).unwrap_or(false),
    };
    if enabled {
        for (word, fallback) in [
            ("hint", b"\x1b[33m".as_slice()),
            ("warning", b"\x1b[1;33m"),
            ("success", b"\x1b[1;32m"),
            ("error", b"\x1b[1;31m"),
        ] {
            let colour = config
                .get(&format!("color.remote.{word}"))
                .and_then(|v| crate::colour::parse(v).ok())
                .unwrap_or_else(|| fallback.to_vec());
            style.keywords.push((word.as_bytes(), colour));
        }
    }
    style
}

fn controls(value: Option<&[u8]>) -> Controls {
    let (mut colour, mut cursor, mut erase, mut all) = (false, false, false, false);
    if let Ok(on) = fori_repo::config_boolean(value) {
        all = on;
    } else {
        for token in value.unwrap_or_default().split(|b| *b == b',') {
            match token {
                b"color" => colour = true,
                b"cursor" => cursor = true,
                b"erase" => erase = true,
                b"true" => all = true,
                b"false" => (colour, cursor, erase, all) = (false, false, false, false),
                _ => eprintln!(
                    "warning: unrecognized value for 'sideband.allowcontrolcharacters': '{}'",
                    String::from_utf8_lossy(token)
                ),
            }
        }
    }
    if all { Controls::All } else { Controls::Selected { colour, cursor, erase } }
}
