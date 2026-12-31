//! Resolve colour once per group, before the renderer takes the output borrow.
use crate::Context;
use fori_core::{Error, Result};
use std::{env, io::IsTerminal, sync::Arc};

type Slot = (Vec<u8>, Vec<u8>);

#[derive(Clone, Debug, Default)]
pub(crate) struct Palette {
    enabled: bool,
    automatic: bool,
    interactive: bool,
    slots: Option<Arc<[Slot]>>,
}

impl Context<'_> {
    pub(crate) fn colour(&self, group: &str) -> Result<Palette> {
        Palette::configured(&self.repo.config, group, self.paging)
    }

    pub(crate) fn reference_colour(&self, use_ui: bool) -> Result<Palette> {
        let config = &self.repo.config;
        Palette::base(config, self.paging, if use_ui { config.raw("color.ui") } else { None }, false)
    }
}
// A true boolean requests automatic color, not unconditional color.
pub(crate) fn forced(value: Option<&[u8]>) -> Result<Option<bool>> {
    match value {
        Some(v) if v.eq_ignore_ascii_case(b"always") => Ok(Some(true)),
        Some(v) if v.eq_ignore_ascii_case(b"never") => Ok(Some(false)),
        Some(v) if v.eq_ignore_ascii_case(b"auto") => Ok(None),
        _ if fori_repo::config_boolean(value)? => Ok(None),
        _ => Ok(Some(false)),
    }
}

pub(crate) fn color_terminal() -> bool {
    env::var_os("TERM").is_some_and(|term| term != "dumb")
}

impl Palette {
    fn base(config: &fori_repo::Config, paging: bool, setting: Option<Option<&[u8]>>, stderr: bool) -> Result<Self> {
        let pager = !stderr
            && (paging
                || env::var_os("GIT_PAGER_IN_USE")
                    .is_some_and(|v| fori_repo::config_boolean(Some(v.as_encoded_bytes())).unwrap_or(false)));
        let terminal =
            if stderr { std::io::stderr().is_terminal() } else { !paging && std::io::stdout().is_terminal() };
        let interactive = terminal || pager;
        let automatic = (terminal || pager && config.boolean("color.pager", true)?) && color_terminal();
        let enabled = forced(setting.flatten())?.unwrap_or(automatic);
        Ok(Palette { enabled, automatic, interactive, slots: None })
    }

    pub(crate) fn advice(config: &fori_repo::Config, use_ui: bool) -> Result<Self> {
        let setting = config.raw("color.advice").or_else(|| if use_ui { config.raw("color.ui") } else { None });
        let base = Self::base(config, false, setting, true)?;
        let mut slots = Vec::new();
        // Only these slots are recognized. Avoid rescanning config for every ignored submodule.
        for (name, key) in [("hint", "color.advice.hint"), ("reset", "color.advice.reset")] {
            if let Some(value) = config.raw(key) {
                let value = value.ok_or_else(|| Error::invalid(format!("missing value for '{key}'")))?;
                slots.push((name.as_bytes().to_vec(), parse(value)?));
            }
        }
        Ok(Palette { slots: (!slots.is_empty()).then(|| Arc::from(slots)), ..base })
    }

    pub(crate) fn configured(config: &fori_repo::Config, group: &str, paging: bool) -> Result<Self> {
        Self::configured_with_ui(config, group, paging, true)
    }

    pub(crate) fn configured_with_ui(
        config: &fori_repo::Config,
        group: &str,
        paging: bool,
        use_ui: bool,
    ) -> Result<Self> {
        let key = format!("color.{group}");
        let group_value = config.raw(&key).or_else(|| if group == "diff" { config.raw("diff.color") } else { None });
        let setting = group_value.or_else(|| if use_ui { config.raw("color.ui") } else { None });
        let base = Self::base(config, paging, setting, false)?;
        let mut slots = Vec::new();
        for (_, name, value) in config.entries() {
            let Some(slot) = name.strip_prefix(key.as_bytes()).and_then(|v| v.strip_prefix(b".")).or_else(|| {
                // The legacy alias shares its namespace with a driver named "color".
                let slot = name.strip_prefix(b"diff.color.")?;
                (group == "diff"
                    && matches!(
                        slot,
                        b"meta"
                            | b"frag"
                            | b"old"
                            | b"new"
                            | b"context"
                            | b"plain"
                            | b"commit"
                            | b"whitespace"
                            | b"func"
                    ))
                .then_some(slot)
            }) else {
                continue;
            };
            if group == "branch" && !crate::branch::colour_slot(slot) {
                continue;
            }
            let value = value
                .ok_or_else(|| Error::invalid(format!("missing value for '{}'", String::from_utf8_lossy(name))))?;
            slots.push((slot.to_vec(), parse(value)?));
        }
        let slots = (!slots.is_empty()).then(|| Arc::from(slots));
        Ok(Palette { slots, ..base })
    }
}

impl Palette {
    /// Decoration follows the output destination even when TERM or color.pager disables colour.
    pub(crate) fn interactive(&self) -> bool {
        self.interactive
    }
    pub(crate) fn enabled(&self) -> bool {
        self.enabled
    }
    pub(crate) fn force(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub(crate) fn auto(mut self) -> Self {
        self.enabled = self.automatic;
        self
    }
    pub(crate) fn reset(&self) -> &'static [u8] {
        if self.enabled { b"\x1b[m" } else { b"" }
    }
    pub(crate) fn slot<'a>(&'a self, name: &str, fallback: &'a [u8]) -> &'a [u8] {
        if !self.enabled {
            return b"";
        }
        self.slots
            .as_deref()
            .unwrap_or_default()
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(name.as_bytes()))
            .map_or(fallback, |(_, value)| value.as_slice())
    }
}

pub(crate) struct Advice {
    colors: Palette,
    instructions: Option<&'static str>,
}

impl Advice {
    pub(crate) fn new(ctx: &Context<'_>, key: &'static str, use_ui: bool) -> Result<Option<Self>> {
        if !crate::advice(&ctx.repo.config, key)? {
            return Ok(None);
        }
        let instructions = ctx.repo.config.raw(key).is_none().then_some(key);
        Ok(Some(Self { colors: Palette::advice(&ctx.repo.config, use_ui)?, instructions }))
    }

    // Git advice.c:vadvise resets each line, including empty lines and the optional footer.
    pub(crate) fn write(&self, out: &mut dyn std::io::Write, message: &[u8]) -> std::io::Result<()> {
        let start = self.colors.slot("hint", b"\x1b[33m");
        let end = self.colors.slot("reset", b"\x1b[m");
        let mut line = |text: &[u8]| {
            out.write_all(start)?;
            out.write_all(if text.is_empty() { b"hint:" } else { b"hint: " })?;
            out.write_all(text)?;
            out.write_all(end)?;
            out.write_all(b"\n")
        };
        for text in message.split_inclusive(|&b| b == b'\n') {
            line(text.strip_suffix(b"\n").unwrap_or(text))?;
        }
        if let Some(key) = self.instructions {
            line(format!("Disable this message with \"git config set --global {key} false\"").as_bytes())?;
        }
        Ok(())
    }
}

fn invalid() -> Error {
    Error::invalid("invalid color value")
}

// Attribute pairs from Git color.c:parse_attr. Git orders the SGR attributes
// by their numeric codes, then emits foreground and background, in that order.
fn attribute(word: &str) -> Option<u8> {
    let negated = word.strip_prefix("no");
    let name = negated.map_or(word, |s| s.strip_prefix('-').unwrap_or(s));
    let (on, off) = match name {
        "bold" => (1, 22),
        "dim" => (2, 22),
        "italic" => (3, 23),
        "ul" => (4, 24),
        "blink" => (5, 25),
        "reverse" => (7, 27),
        "strike" => (9, 29),
        _ => return None,
    };
    Some(if negated.is_some() { off } else { on })
}

fn colour_code(word: &str, bg: bool) -> Result<Option<String>> {
    let offset: u8 = if bg { 10 } else { 0 };
    if matches!(word, "normal" | "-1") {
        return Ok(None);
    }
    if word == "default" {
        return Ok(Some((39 + offset).to_string()));
    }
    if let Some(hex) = word.strip_prefix('#') {
        let width = match hex.len() {
            3 => 1,
            6 => 2,
            _ => return Err(invalid()),
        };
        let mut code = format!("{};2", 38 + offset);
        for chunk in hex.as_bytes().chunks_exact(width) {
            let value =
                u8::from_str_radix(std::str::from_utf8(chunk).map_err(|_| invalid())?, 16).map_err(|_| invalid())?;
            let byte = if width == 1 { value.saturating_mul(17) } else { value };
            code.push(';');
            code.push_str(&byte.to_string());
        }
        return Ok(Some(code));
    }
    let number = if let Ok(n) = word.parse::<u8>() {
        n
    } else {
        let name = word.strip_prefix("bright").unwrap_or(word);
        let n = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white"]
            .iter()
            .position(|&s| s == name)
            .ok_or_else(invalid)?;
        u8::try_from(n).map_err(|_| invalid())? + if name == word { 0 } else { 8 }
    };
    Ok(Some(match number {
        0..=7 => (30 + offset + number).to_string(),
        8..=15 => (82 + offset + number).to_string(),
        n => format!("{};5;{n}", 38 + offset),
    }))
}

pub(crate) fn parse(value: &[u8]) -> Result<Vec<u8>> {
    let mut reset = false;
    let mut attrs = Vec::new();
    let mut colours = Vec::new();
    for word in std::str::from_utf8(value).map_err(|_| invalid())?.split_ascii_whitespace() {
        if word.eq_ignore_ascii_case("reset") {
            reset = true;
        } else if let Some(n) = attribute(word) {
            if !attrs.contains(&n) {
                attrs.push(n);
            }
        } else if colours.len() < 2 {
            colours.push(colour_code(&word.to_ascii_lowercase(), !colours.is_empty())?);
        } else {
            return Err(invalid());
        }
    }
    attrs.sort_unstable();
    let mut parts = Vec::new();
    if reset {
        parts.push(String::new());
    }
    parts.extend(attrs.into_iter().map(|a| a.to_string()));
    parts.extend(colours.into_iter().flatten());
    Ok(if parts.is_empty() { Vec::new() } else { format!("\x1b[{}m", parts.join(";")).into_bytes() })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sgr_order_and_colours() -> Result<()> {
        assert_eq!(parse(b"red brightblue ul bold")?, b"\x1b[1;4;31;104m");
        assert_eq!(parse(b"reset #09f 200 no-bold")?, b"\x1b[;22;38;2;0;153;255;48;5;200m");
        assert_eq!(parse(b"normal")?, b"");
        assert!(parse(b"red blue green").is_err());
        assert!(parse(b"256").is_err());
        Ok(())
    }
}
