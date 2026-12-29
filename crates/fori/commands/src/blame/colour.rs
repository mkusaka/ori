use crate::colour::parse;
use fori_core::{Error, Result};
use fori_repo::Config;
use std::io::Write;

#[derive(Default)]
pub(super) struct Selection {
    pub(super) repeated: bool,
    pub(super) recent: bool,
}

#[derive(Default)]
pub(super) struct Colours {
    repeated: Option<Vec<u8>>,
    scale: Vec<(u64, Vec<u8>)>,
}

impl Selection {
    pub(super) fn resolve(mut self, config: &Config) -> Result<Colours> {
        if !self.repeated && !self.recent {
            for value in config.all("blame.coloring") {
                match value {
                    Some(b"repeatedLines") => self.repeated = true,
                    Some(b"highlightRecent") => self.recent = true,
                    Some(b"none") => self = Self::default(),
                    None => return Err(Error::invalid("missing value for 'blame.coloring'")),
                    _ => return Err(Error::unsupported("blame.coloring")),
                }
            }
        }
        let mut colours = Colours::default();
        if self.repeated {
            let mut code = Vec::new();
            for value in config.all("color.blame.repeatedlines") {
                match value {
                    Some(v) => code = parse(v)?,
                    None => {
                        let _ = writeln!(
                            std::io::stderr().lock(),
                            "warning: missing value for 'color.blame.repeatedLines'"
                        );
                    }
                }
            }
            if code.is_empty() {
                code.extend_from_slice(b"\x1b[36m");
            }
            colours.repeated = Some(code);
        }
        if self.recent {
            // Default age bands from Git builtin/blame.c:setup_default_color_by_age.
            let value = config.get("color.blame.highlightrecent").unwrap_or(b"blue,12 month ago,white,1 month ago,red");
            let mut fields = value.split(|&b| b == b',').map(<[u8]>::trim_ascii);
            loop {
                let colour = parse(fields.next().ok_or_else(|| Error::invalid("must end with a color"))?)?;
                let Some(date) = fields.next() else {
                    colours.scale.push((u64::MAX, colour));
                    break;
                };
                colours.scale.push((cutoff(date)?, colour));
            }
        }
        Ok(colours)
    }
}

impl Colours {
    pub(super) fn band(&self, date: &[u8]) -> Option<usize> {
        if self.scale.is_empty() {
            return None;
        }
        let time = std::str::from_utf8(date.split(|&b| b == b' ').next()?).ok()?.parse::<u64>().ok()?;
        self.scale.iter().position(|(limit, _)| time <= *limit)
    }

    pub(super) fn prefix(&self, repeated: bool, band: Option<usize>) -> Option<&[u8]> {
        if repeated && let Some(code) = &self.repeated {
            return Some(code);
        }
        self.scale.get(band?).map(|(_, code)| code.as_slice())
    }
}

fn cutoff(value: &[u8]) -> Result<u64> {
    let Some(count) = value.strip_suffix(b" month ago").or_else(|| value.strip_suffix(b" months ago")) else {
        return super::since(value);
    };
    let invalid = || Error::unsupported("blame color date");
    let n = std::str::from_utf8(count).ok().and_then(|s| s.parse::<u32>().ok()).ok_or_else(invalid)?;
    let zone = jiff::tz::TimeZone::try_system().map_err(|_| invalid())?;
    let now = jiff::Timestamp::now().to_zoned_datetime(zone.clone());
    // Normalize days past the end of the target month into the next month.
    let months = jiff::Span::new().try_months(i64::from(n)).map_err(|_| invalid())?;
    let days = jiff::Span::new().days(i64::from(now.day()) - 1);
    let date =
        now.date().first_of_month().checked_sub(months).and_then(|d| d.checked_add(days)).map_err(|_| invalid())?;
    let stamp = date.to_datetime(now.time()).to_zoned_datetime(zone).map_err(|_| invalid())?.timestamp();
    stamp.as_second().try_into().map_err(|_| invalid())
}
