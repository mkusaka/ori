//! Date parsing and formatting. Ported from date.c.
//!
//! GIT - The information manager from hell
//!
//! Copyright (C) Linus Torvalds, 2005
//!
//! `struct tm` is the C library's own type, because `mktime()`, `strftime()`
//! and the local time zone rules are observable behaviour.

use crate::cstdlib::{at, atoi, strtol, strtoumax};
use crate::ctype::{isalnum, isalpha, isdigit};
use crate::strbuf::{addftime, rtrim};
use crate::trace::gettimeofday;
use crate::usage::b;
use crate::wrapper::getenv;
use libc::tm;

#[cfg(kani)]
mod proofs;
#[cfg(kani)]
mod libc {
    pub use super::proofs::{convert as gmtime_r, convert as localtime_r};
    pub use ::libc::{isatty, mktime, tm};
}

/// `timestamp_t`: seconds since the epoch.
pub type Timestamp = u64;

pub const TIME_MAX: Timestamp = Timestamp::MAX;

/// An all-zero `struct tm`.
fn zero_tm() -> tm {
    tm {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 0,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: std::ptr::null_mut(),
    }
}

/// `gmtime_r()`: false if the year does not fit.
fn gmtime(time: i64, tm: &mut tm) -> bool {
    // SAFETY: both pointers are valid for the duration of the call.
    !unsafe { libc::gmtime_r(&time, tm) }.is_null()
}

/// `localtime_r()`: false if the year does not fit.
pub(crate) fn localtime(time: i64, tm: &mut tm) -> bool {
    // SAFETY: both pointers are valid for the duration of the call.
    !unsafe { libc::localtime_r(&time, tm) }.is_null()
}

/// `mktime()`, which also normalizes `tm`.
fn mktime(tm: &mut tm) -> i64 {
    // SAFETY: the pointer is valid; mktime ignores `tm_zone` on input.
    unsafe { libc::mktime(tm) }
}

/// `time(NULL)`, which is `git_time()`: `time()` may lag behind
/// `gettimeofday()` and the times of files.
pub fn time_now() -> i64 {
    gettimeofday().0
}

/// This is like mktime, but without normalization of tm_wday and tm_yday.
pub fn tm_to_time_t(tm: &tm) -> i64 {
    const MDAYS: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let year = i64::from(tm.tm_year) - 70;
    let mut day = i64::from(tm.tm_mday);

    if !(0..=129).contains(&year) {
        // algo only works for 1970-2099
        return -1;
    }
    let Some(mdays) = usize::try_from(tm.tm_mon).ok().and_then(|month| MDAYS.get(month)) else {
        return -1;
    };
    if tm.tm_mon < 2 || (year + 2) % 4 != 0 {
        day -= 1;
    }
    if tm.tm_hour < 0 || tm.tm_min < 0 || tm.tm_sec < 0 {
        return -1;
    }
    (year * 365 + (year + 1) / 4 + mdays + day) * 24 * 60 * 60
        + i64::from(tm.tm_hour) * 60 * 60
        + i64::from(tm.tm_min) * 60
        + i64::from(tm.tm_sec)
}

const MONTH_NAMES: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

const WEEKDAY_NAMES: [&str; 7] = ["Sundays", "Mondays", "Tuesdays", "Wednesdays", "Thursdays", "Fridays", "Saturdays"];

/// Convert from the "[+-]HHMM" timezone format to minutes. This format is used
/// for example as part of commit headers and reflogs. For example, the
/// timezone -0100 is converted to -60 minutes.
pub fn tz_to_minutes(tz: i32) -> i32 {
    // Truncating division keeps the sign, so both signs work alike.
    (tz / 100) * 60 + tz % 100
}

/// The inverse of [`tz_to_minutes`].
pub fn minutes_to_tz(minutes: i32) -> i32 {
    (minutes / 60) * 100 + minutes % 60
}

fn gm_time_t(time: Timestamp, tz: i32) -> i64 {
    let minutes = tz_to_minutes(tz);
    let seconds = minutes.wrapping_mul(60);

    if minutes > 0 {
        if time.checked_add_signed(i64::from(seconds)).is_none() {
            die!("Timestamp+tz too large: {} +{:04}", time, tz);
        }
    } else if time < seconds.wrapping_neg() as Timestamp {
        die!("Timestamp before Unix epoch: {} {:04}", time, tz);
    }
    let time = time.wrapping_add_signed(i64::from(seconds));
    if date_overflows(time) {
        die!("Timestamp too large for this system: {}", time);
    }
    time as i64
}

/// The "tz" thing is passed in as this strange "decimal parse of tz" thing,
/// which means that tz -0100 is passed in as the integer -100, even though it
/// means "sixty minutes off"
fn time_to_tm(time: Timestamp, tz: i32, tm: &mut tm) -> bool {
    gmtime(gm_time_t(time, tz), tm)
}

/// Fill in the localtime 'struct tm' for the supplied time, and return the
/// local tz.
fn local_time_tzoffset(t: i64, tm: &mut tm) -> i32 {
    localtime(t, tm);
    let t_local = tm_to_time_t(tm);
    if t_local == -1 {
        return 0; // error; just use +0000
    }
    let (eastwest, offset) = if t_local < t { (-1, t - t_local) } else { (1, t_local - t) };
    minutes_to_tz(offset as i32 / 60) * eastwest
}

/// What value of "tz" was in effect back then at "time" in the local timezone?
fn local_tzoffset(time: Timestamp) -> i32 {
    if date_overflows(time) {
        die!("Timestamp too large for this system: {}", time);
    }
    local_time_tzoffset(time as i64, &mut zero_tm())
}

/// The current time in seconds, unless overridden by the test suite.
fn get_time() -> i64 {
    match getenv("GIT_TEST_DATE_NOW") {
        Some(x) => i64::from(atoi(&x)),
        None => time_now(),
    }
}

pub fn show_date_relative(time: Timestamp, timebuf: &mut Vec<u8>) {
    let now = get_time() as Timestamp;
    if now < time {
        timebuf.extend_from_slice(&tr!("in the future").0);
        return;
    }
    let mut diff = now - time;
    if diff < 90 {
        timebuf.extend(trn!(diff, "{} second ago", "{} seconds ago", diff).0);
        return;
    }
    // Turn it into minutes
    diff = (diff + 30) / 60;
    if diff < 90 {
        timebuf.extend(trn!(diff, "{} minute ago", "{} minutes ago", diff).0);
        return;
    }
    // Turn it into hours
    diff = (diff + 30) / 60;
    if diff < 36 {
        timebuf.extend(trn!(diff, "{} hour ago", "{} hours ago", diff).0);
        return;
    }
    // We deal with number of days from here on
    diff = (diff + 12) / 24;
    if diff < 14 {
        timebuf.extend(trn!(diff, "{} day ago", "{} days ago", diff).0);
        return;
    }
    // Say weeks for the past 10 weeks or so
    if diff < 70 {
        let n = (diff + 3) / 7;
        timebuf.extend(trn!(n, "{} week ago", "{} weeks ago", n).0);
        return;
    }
    // Say months for the past 12 months or so
    if diff < 365 {
        let n = (diff + 15) / 30;
        timebuf.extend(trn!(n, "{} month ago", "{} months ago", n).0);
        return;
    }
    // Give years and months for 5 years or so
    if diff < 1825 {
        let totalmonths = (diff * 12 * 2 + 365) / (365 * 2);
        let years = totalmonths / 12;
        let months = totalmonths % 12;
        if months == 0 {
            timebuf.extend(trn!(years, "{} year ago", "{} years ago", years).0);
            return;
        }
        let years = trn!(years, "{} year", "{} years", years);
        // TRANSLATORS: the first argument is "<n> years"
        timebuf.extend(trn!(months, "{}, {} month ago", "{}, {} months ago", years, months).0);
        return;
    }
    // Otherwise, just years. Centuries is probably overkill.
    let n = (diff + 183) / 365;
    timebuf.extend(trn!(n, "{} year ago", "{} years ago", n).0);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DateModeType {
    #[default]
    Normal,
    Human,
    Relative,
    Short,
    Iso8601,
    Iso8601Strict,
    Rfc2822,
    Strftime,
    Raw,
    Unix,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DateMode {
    pub mode_type: DateModeType,
    pub local: bool,
    /// The format for [`addftime`]; only used by `Strftime`.
    pub strftime_fmt: Vec<u8>,
}

/// `DATE_MODE(t)` and `date_mode_from_type()`.
impl From<DateModeType> for DateMode {
    fn from(mode_type: DateModeType) -> DateMode {
        if mode_type == DateModeType::Strftime {
            BUG!("cannot create anonymous strftime date_mode struct");
        }
        DateMode { mode_type, ..Default::default() }
    }
}

fn short_name(names: &'static [&'static str], index: i32) -> &'static str {
    &names[index as usize][..3]
}

fn show_date_normal(buf: &mut Vec<u8>, time: Timestamp, tm: &tm, tz: i32, human_tm: &tm, human_tz: i32, local: bool) {
    #[derive(Default)]
    struct Hide {
        year: bool,
        date: bool,
        wday: bool,
        time: bool,
        seconds: bool,
        tz: bool,
    }
    let mut hide = Hide { tz: local || tz == human_tz, year: tm.tm_year == human_tm.tm_year, ..Default::default() };
    if hide.year && tm.tm_mon == human_tm.tm_mon {
        if tm.tm_mday > human_tm.tm_mday {
            // Future date: think timezones
        } else if tm.tm_mday == human_tm.tm_mday {
            hide.date = true;
            hide.wday = true;
        } else if tm.tm_mday + 5 > human_tm.tm_mday {
            // Leave just weekday if it was a few days ago
            hide.date = true;
        }
    }

    // Show "today" times as just relative times
    if hide.wday {
        show_date_relative(time, buf);
        return;
    }

    // Always hide seconds for human-readable.
    // Hide timezone if showing date.
    // Hide weekday and time if showing year.
    //
    // The logic here is two-fold:
    //  (a) only show details when recent enough to matter
    //  (b) keep the maximum length "similar", and in check
    if human_tm.tm_year != 0 {
        hide.seconds = true;
        hide.tz |= !hide.date;
        hide.time = !hide.year;
        hide.wday = hide.time;
    }

    if !hide.wday {
        addf!(*buf, "{} ", short_name(&WEEKDAY_NAMES, tm.tm_wday));
    }
    if !hide.date {
        addf!(*buf, "{} {} ", short_name(&MONTH_NAMES, tm.tm_mon), tm.tm_mday);
    }

    // Do we want AM/PM depending on locale?
    if !hide.time {
        addf!(*buf, "{:02}:{:02}", tm.tm_hour, tm.tm_min);
        if !hide.seconds {
            addf!(*buf, ":{:02}", tm.tm_sec);
        }
    } else {
        rtrim(buf);
    }

    if !hide.year {
        addf!(*buf, " {}", full_year(tm));
    }

    if !hide.tz {
        addf!(*buf, " {:+05}", tz);
    }
}

fn full_year(tm: &tm) -> i32 {
    tm.tm_year.wrapping_add(1900)
}

/// Convert before reading the calendar fields, falling back to the UTC epoch.
fn display_calendar(time: Timestamp, mut tz: i32, local: bool, tm: &mut tm) -> (i32, i32, i32, i32) {
    let ok = if local { localtime(time as i64, tm) } else { time_to_tm(time, tz, tm) };
    if !ok {
        time_to_tm(0, 0, tm);
        tz = 0;
    }
    (tz, full_year(tm), tm.tm_mon + 1, tm.tm_mday)
}

/// Format <'time', 'timezone'> according to 'mode' and return it.
pub fn show_date(time: Timestamp, mut tz: i32, mode: &DateMode) -> Vec<u8> {
    let mut tm = zero_tm();
    let mut human_tm = zero_tm();
    let mut human_tz = -1;
    let mut timebuf = Vec::new();

    if mode.mode_type == DateModeType::Unix {
        addf!(timebuf, "{time}");
        return timebuf;
    }

    if mode.mode_type == DateModeType::Human {
        // Fill in the data for "current time" in human_tz and human_tm
        human_tz = local_time_tzoffset(get_time(), &mut human_tm);
    }

    if mode.local {
        tz = local_tzoffset(time);
    }

    if mode.mode_type == DateModeType::Raw {
        addf!(timebuf, "{time} {tz:+05}");
        return timebuf;
    }

    if mode.mode_type == DateModeType::Relative {
        show_date_relative(time, &mut timebuf);
        return timebuf;
    }

    let (tz, year, month, day) = display_calendar(time, tz, mode.local, &mut tm);
    let (hour, min, sec) = (tm.tm_hour, tm.tm_min, tm.tm_sec);
    match mode.mode_type {
        DateModeType::Short => addf!(timebuf, "{year:04}-{month:02}-{day:02}"),
        DateModeType::Iso8601 => {
            addf!(timebuf, "{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02} {tz:+05}");
        }
        DateModeType::Iso8601Strict => {
            addf!(timebuf, "{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}");
            if tz == 0 {
                timebuf.push(b'Z');
            } else {
                timebuf.push(if tz >= 0 { b'+' } else { b'-' });
                let tz = tz.wrapping_abs();
                addf!(timebuf, "{:02}:{:02}", tz / 100, tz % 100);
            }
        }
        DateModeType::Rfc2822 => {
            let (wday, mon) = (short_name(&WEEKDAY_NAMES, tm.tm_wday), short_name(&MONTH_NAMES, tm.tm_mon));
            addf!(timebuf, "{wday}, {day} {mon} {year} {hour:02}:{min:02}:{sec:02} {tz:+05}");
        }
        DateModeType::Strftime => addftime(&mut timebuf, &mode.strftime_fmt, &tm, tz, !mode.local),
        _ => show_date_normal(&mut timebuf, time, &tm, tz, &human_tm, human_tz, mode.local),
    }
    timebuf
}

/// Check these. And note how it doesn't do the summer-time conversion.
///
/// In my world, it's always summer, and things are probably a bit off in other
/// ways too.
///
/// The fields are the name, the offset in hours and whether it is daylight
/// saving time.
#[rustfmt::skip]
const TIMEZONE_NAMES: &[(&str, i32, i32)] = &[
    ("IDLW", -12, 0), // International Date Line West
    ("NT",   -11, 0), // Nome
    ("CAT",  -10, 0), // Central Alaska
    ("HST",  -10, 0), // Hawaii Standard
    ("HDT",  -10, 1), // Hawaii Daylight
    ("YST",   -9, 0), // Yukon Standard
    ("YDT",   -9, 1), // Yukon Daylight
    ("PST",   -8, 0), // Pacific Standard
    ("PDT",   -8, 1), // Pacific Daylight
    ("MST",   -7, 0), // Mountain Standard
    ("MDT",   -7, 1), // Mountain Daylight
    ("CST",   -6, 0), // Central Standard
    ("CDT",   -6, 1), // Central Daylight
    ("EST",   -5, 0), // Eastern Standard
    ("EDT",   -5, 1), // Eastern Daylight
    ("AST",   -3, 0), // Atlantic Standard
    ("ADT",   -3, 1), // Atlantic Daylight
    ("WAT",   -1, 0), // West Africa

    ("GMT",    0, 0), // Greenwich Mean
    ("UTC",    0, 0), // Universal (Coordinated)
    ("Z",      0, 0), // Zulu, alias for UTC

    ("WET",    0, 0), // Western European
    ("BST",    0, 1), // British Summer
    ("CET",    1, 0), // Central European
    ("MET",    1, 0), // Middle European
    ("MEWT",   1, 0), // Middle European Winter
    ("MEST",   1, 1), // Middle European Summer
    ("CEST",   1, 1), // Central European Summer
    ("MESZ",   1, 1), // Middle European Summer
    ("FWT",    1, 0), // French Winter
    ("FST",    1, 1), // French Summer
    ("EET",    2, 0), // Eastern Europe, USSR Zone 1
    ("EEST",   2, 1), // Eastern European Daylight
    ("WAST",   7, 0), // West Australian Standard
    ("WADT",   7, 1), // West Australian Daylight
    ("CCT",    8, 0), // China Coast, USSR Zone 7
    ("JST",    9, 0), // Japan Standard, USSR Zone 8
    ("EAST",  10, 0), // Eastern Australian Standard
    ("EADT",  10, 1), // Eastern Australian Daylight
    ("GST",   10, 0), // Guam Standard, USSR Zone 9
    ("NZT",   12, 0), // New Zealand
    ("NZST",  12, 0), // New Zealand Standard
    ("NZDT",  12, 1), // New Zealand Daylight
    ("IDLE",  12, 0), // International Date Line East
];

/// The length of the common prefix, or 0 if `date` goes on with a letter or
/// digit that does not match.
fn match_string(date: &[u8], s: &str) -> usize {
    let common = date.iter().zip(s.as_bytes()).take_while(|(a, b)| a.eq_ignore_ascii_case(b)).count();
    if isalnum(at(date, common)) { 0 } else { common }
}

/// The length of the word at the start of `date`, at least 1.
fn skip_alpha(date: &[u8]) -> usize {
    1 + date[1..].iter().take_while(|&&c| isalpha(c)).count()
}

/// The index of the first of `names` of which `date` has at least 3 letters.
fn match_name(date: &[u8], names: &[&str]) -> Option<(i32, usize)> {
    names.iter().zip(0..).map(|(name, i)| (i, match_string(date, name))).find(|&(_, len)| len >= 3)
}

/// Parse month, weekday, or timezone name
fn match_alpha(date: &[u8], tm: &mut tm, offset: &mut i32) -> usize {
    if let Some((i, len)) = match_name(date, &MONTH_NAMES) {
        tm.tm_mon = i;
        return len;
    }

    if let Some((i, len)) = match_name(date, &WEEKDAY_NAMES) {
        tm.tm_wday = i;
        return len;
    }

    for &(name, off, dst) in TIMEZONE_NAMES {
        let len = match_string(date, name);
        if len >= 3 || len == name.len() {
            // This is bogus, but we like summer
            let off = off + dst;

            // Only use the tz name offset if we don't have anything better
            if *offset == -1 {
                *offset = 60 * off;
            }
            return len;
        }
    }

    if match_string(date, "PM") == 2 {
        tm.tm_hour = (tm.tm_hour % 12) + 12;
        return 2;
    }

    if match_string(date, "AM") == 2 {
        tm.tm_hour %= 12;
        return 2;
    }

    // ISO-8601 allows yyyymmDD'T'HHMMSS, with less precision
    if date[0] == b'T' && isdigit(at(date, 1)) && tm.tm_hour == -1 {
        tm.tm_min = 0;
        tm.tm_sec = 0;
        return 1;
    }

    // BAD CRAP
    skip_alpha(date)
}

/// Returns whether the date was accepted. Without `now_tm`, `tm` may be
/// modified even if it was not.
fn set_date(year: i32, month: i32, day: i32, now_tm: Option<&tm>, now: i64, tm: &mut tm) -> bool {
    if !(month > 0 && month < 13 && day > 0 && day < 32) {
        return false;
    }
    let mut check = *tm;
    let r = if now_tm.is_some() { &mut check } else { &mut *tm };

    r.tm_mon = month - 1;
    r.tm_mday = day;
    if year == -1 {
        let Some(now_tm) = now_tm else {
            return false;
        };
        r.tm_year = now_tm.tm_year;
    } else if (1970..2100).contains(&year) {
        r.tm_year = year - 1900;
    } else if year > 70 && year < 100 {
        r.tm_year = year;
    } else if year < 38 {
        r.tm_year = year + 100;
    } else {
        return false;
    }
    if now_tm.is_none() {
        return true;
    }

    // Be it commit time or author time, it does not make sense to specify
    // timestamp way into the future. Make sure it is not later than ten days
    // from now...
    let specified = tm_to_time_t(&check);
    if specified != -1 && now + 10 * 24 * 3600 < specified {
        return false;
    }
    tm.tm_mon = check.tm_mon;
    tm.tm_mday = check.tm_mday;
    if year != -1 {
        tm.tm_year = check.tm_year;
    }
    true
}

/// Returns whether the time was accepted.
fn set_time(hour: i64, minute: i64, second: i64, tm: &mut tm) -> bool {
    // We accept 61st second because of leap second
    let ok = (0..=24).contains(&hour) && (0..60).contains(&minute) && (0..=60).contains(&second);
    if ok {
        tm.tm_hour = hour as i32;
        tm.tm_min = minute as i32;
        tm.tm_sec = second as i32;
    }
    ok
}

fn is_date_known(tm: &tm) -> bool {
    tm.tm_year != -1 && tm.tm_mon != -1 && tm.tm_mday != -1
}

/// `end` is the offset of the separator `c` that follows `num` in `date`.
/// Returns the number of bytes consumed, or 0.
fn match_multi_number(num: Timestamp, c: u8, date: &[u8], mut end: usize, tm: &mut tm, mut now: i64) -> usize {
    let number = |end: &mut usize| {
        let (value, used) = strtol(&date[*end + 1..]);
        *end += 1 + used;
        value
    };

    let num2 = number(&mut end);
    let mut num3 = -1;
    if at(date, end) == c && isdigit(at(date, end + 1)) {
        num3 = number(&mut end);
    }

    // Time? Date?
    if c == b':' {
        if num3 < 0 {
            num3 = 0;
        }
        if !set_time(num as i64, num2, num3, tm) {
            return 0;
        }
        // If %H:%M:%S was just parsed followed by: .<num4>
        // Consider (& discard) it as fractional second
        // if %Y%m%d is parsed before.
        if at(date, end) == b'.' && isdigit(at(date, end + 1)) && is_date_known(tm) {
            number(&mut end);
        }
        return end;
    }

    if now == 0 {
        now = time_now();
    }
    let mut now_tm = zero_tm();
    let refuse_future = gmtime(now, &mut now_tm).then_some(&now_tm);
    let (n1, n2, n3) = (num as i32, num2 as i32, num3 as i32);

    let matched =
        // yyyy-mm-dd? yyyy-dd-mm?
        (num > 70 && (set_date(n1, n2, n3, None, now, tm) || set_date(n1, n3, n2, None, now, tm)))
        // Our eastern European friends say dd.mm.yy[yy] is the norm there, so
        // giving precedence to mm/dd/yy[yy] form only when separator is not
        // '.'
        || (c != b'.' && set_date(n3, n1, n2, refuse_future, now, tm))
        // European dd.mm.yy[yy] or funny US dd/mm/yy[yy]
        || set_date(n3, n2, n1, refuse_future, now, tm)
        // Funny European mm.dd.yy
        || (c == b'.' && set_date(n3, n1, n2, refuse_future, now, tm));
    if matched { end } else { 0 }
}

/// Have we filled in any part of the time/date yet?
/// We just do a binary 'and' to see if the sign bit is set in all the values.
fn nodate(tm: &tm) -> bool {
    (tm.tm_year & tm.tm_mon & tm.tm_mday & tm.tm_hour & tm.tm_min & tm.tm_sec) < 0
}

/// Have we seen an ISO-8601-alike date, i.e. 20220101T0,
/// In which, hour is still unset,
/// and minutes and second has been set to 0.
fn maybeiso8601(tm: &tm) -> bool {
    tm.tm_hour == -1 && tm.tm_min == 0 && tm.tm_sec == 0
}

/// We've seen a digit. Time? Year? Date?
fn match_digit(date: &[u8], tm: &mut tm, offset: &mut i32, tm_gmt: &mut bool) -> usize {
    let (num, mut end) = strtoumax(date);

    // Seconds since 1970? We trigger on that for any numbers with more than 8
    // digits. This is because we don't want to rule out numbers like 20070606
    // as a YYYYMMDD date.
    if num >= 100000000 && nodate(tm) && gmtime(num as i64, tm) {
        *tm_gmt = true;
        return end;
    }

    // Check for special formats: num[-.:/]num[same]num
    let c = at(date, end);
    if matches!(c, b':' | b'.' | b'/' | b'-') && isdigit(at(date, end + 1)) {
        let len = match_multi_number(num, c, date, end, tm, 0);
        if len != 0 {
            return len;
        }
    }

    // None of the special formats? Try to guess what the number meant. We use
    // the number of digits to make a more educated guess..
    let n = date.iter().take_while(|&&c| isdigit(c)).count();

    // 8 digits, compact style of ISO-8601's date: YYYYmmDD
    // 6 digits, compact style of ISO-8601's time: HHMMSS
    if n == 8 || n == 6 {
        let (num1, num2, num3) = (num / 10000, (num % 10000) / 100, num % 100);
        if n == 8 {
            set_date(num1 as i32, num2 as i32, num3 as i32, None, time_now(), tm);
        } else if set_time(num1 as i64, num2 as i64, num3 as i64, tm) && c == b'.' && isdigit(at(date, end + 1)) {
            end += 1 + strtoumax(&date[end + 1..]).1;
        }
        return end;
    }

    // reduced precision of ISO-8601's time: HHMM or HH
    if maybeiso8601(tm) {
        let (num1, num2) = if n == 4 { (num / 100, num % 100) } else { (num, 0) };
        if (n == 4 || n == 2) && !nodate(tm) && set_time(num1 as i64, num2 as i64, 0, tm) {
            return n;
        }
        // We thought this is an ISO-8601 time string, we set minutes and
        // seconds to 0, turn out it isn't, rollback the change.
        tm.tm_min = -1;
        tm.tm_sec = -1;
    }

    // Four-digit year or a timezone?
    if n == 4 {
        if num <= 1400 && *offset == -1 {
            *offset = (num / 100 * 60 + num % 100) as i32;
        } else if num > 1900 && num < 2100 {
            tm.tm_year = num as i32 - 1900;
        }
        return n;
    }

    // Ignore lots of numerals. We took care of 4-digit years above.
    // Days or months must be one or two digits.
    if n > 2 {
        return n;
    }
    let num = num as i32;

    // NOTE! We will give precedence to day-of-month over month or year numbers
    // in the 1-12 range. So 05 is always "mday 5", unless we already have a
    // mday..
    //
    // IOW, 01 Apr 05 parses as "April 1st, 2005".
    if num > 0 && num < 32 && tm.tm_mday < 0 {
        tm.tm_mday = num;
        return n;
    }

    // Two-digit year?
    if n == 2 && tm.tm_year < 0 {
        if num < 10 && tm.tm_mday >= 0 {
            tm.tm_year = num + 100;
            return n;
        }
        if num >= 70 {
            tm.tm_year = num;
            return n;
        }
    }

    if num > 0 && num < 13 && tm.tm_mon < 0 {
        tm.tm_mon = num - 1;
    }

    n
}

fn match_tz(date: &[u8], offp: &mut i32) -> usize {
    let (value, n) = strtoumax(&date[1..]);
    let mut hour = value as i32;
    let mut end = 1 + n;
    let mut min = 0;

    if n == 4 {
        // hhmm
        min = hour % 100;
        hour /= 100;
    } else if n != 2 {
        min = 99; // random crap
    } else if at(date, end) == b':' {
        // hh:mm?
        let (value, used) = strtoumax(&date[end + 1..]);
        min = value as i32;
        end += 1 + used;
        if end - 1 != 5 {
            min = 99; // random crap
        }
    } // otherwise we parsed "hh"

    // Don't accept any random crap. Even though some places have offset larger
    // than 12 hours (e.g. Pacific/Kiritimati is at UTC+14), there is something
    // wrong if hour part is much larger than that. We might also want to check
    // that the minutes are divisible by 15 or something too. (Offset of
    // Kathmandu, Nepal is UTC+5:45)
    if min < 60 && hour < 24 {
        let offset = hour * 60 + min;
        *offp = if date[0] == b'-' { -offset } else { offset };
    }
    end
}

fn date_string(date: Timestamp, offset: i32, buf: &mut Vec<u8>) {
    let sign = if offset < 0 { '-' } else { '+' };
    let offset = offset.wrapping_abs();
    addf!(*buf, "{date} {sign}{:02}{:02}", offset / 60, offset % 60);
}

/// Parse a string like "0 +0000" as ancient timestamp near epoch, but only
/// when it appears not as part of any other string.
fn match_object_header_date(date: &[u8]) -> Option<(Timestamp, i32)> {
    if !isdigit(at(date, 0)) {
        return None;
    }
    let (stamp, end) = strtoumax(date);
    let sign = at(date, end + 1);
    if at(date, end) != b' ' || stamp == TIME_MAX || (sign != b'+' && sign != b'-') {
        return None;
    }
    let zone = &date[end + 2..];
    let (ofs, used) = strtol(zone);
    if used != 4 || !matches!(at(zone, used), 0 | b'\n') {
        return None;
    }
    let ofs = tz_to_minutes(ofs as i32);
    Some((stamp, if sign == b'-' { -ofs } else { ofs }))
}

/// timestamp of 2099-12-31T23:59:59Z, including 32 leap days
const TIMESTAMP_MAX: Timestamp = ((2100 - 1970) * 365 + 32) * 24 * 60 * 60 - 1;

/// Parses `date` into a timestamp and the offset of its time zone in minutes.
///
/// Gr. strptime is crap for this; it doesn't have a way to require RFC2822
/// (i.e. English) day/month names, and it doesn't work correctly with %z.
pub fn parse_date_basic(date: &[u8]) -> Option<(Timestamp, i32)> {
    let mut tm = zero_tm();
    tm.tm_year = -1;
    tm.tm_mon = -1;
    tm.tm_mday = -1;
    tm.tm_isdst = -1;
    tm.tm_hour = -1;
    tm.tm_min = -1;
    tm.tm_sec = -1;
    let mut offset = -1;
    let mut tm_gmt = false;

    if let Some(header_date) = date.strip_prefix(b"@").and_then(match_object_header_date) {
        return Some(header_date);
    }
    let mut rest = date;
    // Stop at end of string or newline
    while let Some(&c) = rest.first().filter(|&&c| c != 0 && c != b'\n') {
        let used = if isalpha(c) {
            match_alpha(rest, &mut tm, &mut offset)
        } else if isdigit(c) {
            match_digit(rest, &mut tm, &mut offset, &mut tm_gmt)
        } else if (c == b'-' || c == b'+') && isdigit(at(rest, 1)) {
            match_tz(rest, &mut offset)
        } else {
            0
        };
        // BAD CRAP if nothing matched
        rest = &rest[used.max(1)..];
    }

    // do not use mktime(), which uses local timezone, here
    let time = tm_to_time_t(&tm);
    if time == -1 {
        return None;
    }

    if offset == -1 {
        // gmtime_r() in match_digit() may have clobbered it
        tm.tm_isdst = -1;
        offset = ((time - mktime(&mut tm)) / 60) as i32;
    }

    let mut timestamp = time as Timestamp;
    if !tm_gmt {
        let seconds = i64::from(offset) * 60;
        if offset > 0 && seconds as Timestamp > timestamp {
            return None;
        }
        if offset < 0 && -seconds as Timestamp > TIMESTAMP_MAX.wrapping_sub(timestamp) {
            return None;
        }
        timestamp = timestamp.wrapping_sub_signed(seconds);
    }

    Some((timestamp, offset))
}

/// Returns `None` if the date is malformed.
pub fn parse_expiry_date(date: &[u8]) -> Option<Timestamp> {
    match date {
        b"never" | b"false" => Some(0),
        // We take over "now" here, which usually translates to the current
        // timestamp. This is because the user really means to expire
        // everything that was done in the past, and by definition reflogs are
        // the record of the past, and there is nothing from the future to be
        // kept.
        b"all" | b"now" => Some(TIME_MAX),
        _ => match approxidate_careful(date) {
            (timestamp, false) => Some(timestamp),
            (_, true) => None,
        },
    }
}

/// Appends the date in the format of object headers; false if it is malformed.
pub fn parse_date(date: &[u8], result: &mut Vec<u8>) -> bool {
    let Some((timestamp, offset)) = parse_date_basic(date) else {
        return false;
    };
    date_string(timestamp, offset, result);
    true
}

fn parse_date_type(format: &[u8]) -> (DateModeType, &[u8]) {
    // Prefixes come after the names that they are a prefix of.
    const NAMES: [(&[u8], DateModeType); 13] = [
        (b"relative", DateModeType::Relative),
        (b"iso8601-strict", DateModeType::Iso8601Strict),
        (b"iso-strict", DateModeType::Iso8601Strict),
        (b"iso8601", DateModeType::Iso8601),
        (b"iso", DateModeType::Iso8601),
        (b"rfc2822", DateModeType::Rfc2822),
        (b"rfc", DateModeType::Rfc2822),
        (b"short", DateModeType::Short),
        (b"default", DateModeType::Normal),
        (b"human", DateModeType::Human),
        (b"raw", DateModeType::Raw),
        (b"unix", DateModeType::Unix),
        (b"format", DateModeType::Strftime),
    ];
    NAMES
        .into_iter()
        .find_map(|(name, mode_type)| Some((mode_type, format.strip_prefix(name)?)))
        .unwrap_or_else(|| die!("unknown date format {}", b(format)))
}

/// Parse a date format for later use with [`show_date`]; dies if it is
/// unknown.
///
/// `pager_in_use` is the function of the same name in pager.c. It is only
/// called for "auto:" formats if standard output is not a terminal.
pub fn parse_date_format(mut format: &[u8], pager_in_use: impl FnOnce() -> bool) -> DateMode {
    // "auto:foo" is "if tty/pager, then foo, otherwise normal"
    if let Some(p) = format.strip_prefix(b"auto:") {
        // SAFETY: isatty only inspects the descriptor.
        format = if unsafe { libc::isatty(1) } != 0 || pager_in_use() { p } else { b"default" };
    }

    // historical alias
    if format == b"local" {
        format = b"default-local";
    }

    let (mode_type, mut p) = parse_date_type(format);
    let mut mode = DateMode { mode_type, ..Default::default() };
    if let Some(rest) = p.strip_prefix(b"-local") {
        mode.local = true;
        p = rest;
    }

    if mode_type == DateModeType::Strftime {
        match p.strip_prefix(b":") {
            Some(fmt) => mode.strftime_fmt = fmt.to_vec(),
            None => die!("date format missing colon separator: {}", b(format)),
        }
    } else if !p.is_empty() {
        die!("unknown date format {}", b(format));
    }
    mode
}

/// Appends the current time in the format of object headers.
pub fn datestamp(out: &mut Vec<u8>) {
    let now = time_now();
    let mut tm = zero_tm();
    localtime(now, &mut tm);
    let offset = (tm_to_time_t(&tm) - now) as i32 / 60;
    date_string(now as Timestamp, offset, out);
}

/// Relative time update (eg "2 days ago"). If we haven't set the time yet, we
/// need to set it from current time.
///
/// The tm->tm_mday field has an additional logic of using negative values for
/// date adjustments: -2 means yesterday and -3 the day before that, and so on.
/// The idea is to defer such adjustments until we are sure there's no explicit
/// mday specification in the approxidate string.
fn update_tm(tm: &mut tm, now: &tm, mut sec: i64) -> i64 {
    if tm.tm_mday < 0 {
        let offset = i64::from(tm.tm_mday) + 1;
        if sec == 0 && offset < 0 {
            sec = -offset * 24 * 60 * 60;
        }
        tm.tm_mday = now.tm_mday;
    }
    if tm.tm_mon < 0 {
        tm.tm_mon = now.tm_mon;
    }
    if tm.tm_year < 0 {
        tm.tm_year = now.tm_year;
        if tm.tm_mon > now.tm_mon {
            tm.tm_year -= 1;
        }
    }

    let n = mktime(tm).wrapping_sub(sec);
    localtime(n, tm);
    n
}

/// Do we have a pending number at the end, or when we see a new one? Let's
/// assume it's a month day, as in "Dec 6, 1992"
fn pending_number(tm: &mut tm, num: &mut i32) {
    let number = std::mem::take(num);
    if number != 0 {
        if tm.tm_mday < 0 && number < 32 {
            tm.tm_mday = number;
        } else if tm.tm_mon < 0 && number < 13 {
            tm.tm_mon = number - 1;
        } else if tm.tm_year < 0 {
            if number > 1969 && number < 2100 {
                tm.tm_year = number - 1900;
            } else if number > 69 && number < 100 {
                tm.tm_year = number;
            } else if number < 38 {
                tm.tm_year = 100 + number;
            }
            // We screw up for number = 00 ?
        }
    }
}

fn date_now(tm: &mut tm, now: &tm, num: &mut i32) {
    *num = 0;
    update_tm(tm, now, 0);
}

fn date_yesterday(tm: &mut tm, now: &tm, num: &mut i32) {
    *num = 0;
    tm.tm_mday = -1;
    update_tm(tm, now, 24 * 60 * 60);
}

fn date_time(tm: &mut tm, hour: i32) {
    // If we do not yet have a specified day, we'll use the most recent version
    // of "hour" relative to now. But that may be yesterday.
    if tm.tm_mday < 0 && tm.tm_hour < hour {
        tm.tm_mday = -2; // eventually handled by update_tm()
    }
    tm.tm_hour = hour;
    tm.tm_min = 0;
    tm.tm_sec = 0;
}

fn date_midnight(tm: &mut tm, _now: &tm, num: &mut i32) {
    pending_number(tm, num);
    date_time(tm, 0);
}

fn date_noon(tm: &mut tm, _now: &tm, num: &mut i32) {
    pending_number(tm, num);
    date_time(tm, 12);
}

fn date_tea(tm: &mut tm, _now: &tm, num: &mut i32) {
    pending_number(tm, num);
    date_time(tm, 17);
}

/// The hour given by a pending number, or else the one set already.
fn pending_hour(tm: &mut tm, num: &mut i32) -> i32 {
    let n = std::mem::take(num);
    if n == 0 {
        return tm.tm_hour;
    }
    tm.tm_min = 0;
    tm.tm_sec = 0;
    n
}

fn date_pm(tm: &mut tm, _now: &tm, num: &mut i32) {
    tm.tm_hour = (pending_hour(tm, num) % 12) + 12;
}

fn date_am(tm: &mut tm, _now: &tm, num: &mut i32) {
    tm.tm_hour = pending_hour(tm, num) % 12;
}

fn date_never(tm: &mut tm, _now: &tm, num: &mut i32) {
    localtime(0, tm);
    *num = 0;
}

fn date_today(tm: &mut tm, now: &tm, num: &mut i32) {
    if tm.tm_hour == now.tm_hour && tm.tm_min == now.tm_min && tm.tm_sec == now.tm_sec {
        date_time(tm, 0);
    }
    *num = 0;
    tm.tm_mday = -1;
    update_tm(tm, now, 0);
}

type SpecialFn = fn(&mut tm, &tm, &mut i32);

const SPECIAL: [(&str, SpecialFn); 9] = [
    ("yesterday", date_yesterday),
    ("noon", date_noon),
    ("midnight", date_midnight),
    ("tea", date_tea),
    ("PM", date_pm),
    ("AM", date_am),
    ("never", date_never),
    ("now", date_now),
    ("today", date_today),
];

const NUMBER_NAME: [&str; 11] = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"];

const TYPELEN: [(&str, u64); 5] =
    [("seconds", 1), ("minutes", 60), ("hours", 60 * 60), ("days", 24 * 60 * 60), ("weeks", 7 * 24 * 60 * 60)];

/// Returns the number of bytes consumed, or `None` if a quantity overflows.
fn approxidate_alpha(date: &[u8], tm: &mut tm, now: &tm, num: &mut i32, touched: &mut bool) -> Option<usize> {
    let end = skip_alpha(date);

    if let Some((i, _)) = match_name(date, &MONTH_NAMES) {
        tm.tm_mon = i;
        *touched = true;
        return Some(end);
    }

    for (name, f) in SPECIAL {
        if match_string(date, name) == name.len() {
            f(tm, now, num);
            *touched = true;
            return Some(end);
        }
    }

    if *num == 0 {
        for (name, i) in NUMBER_NAME.iter().zip(0..).skip(1) {
            if match_string(date, name) == name.len() {
                *num = i;
                *touched = true;
                return Some(end);
            }
        }
        if match_string(date, "last") == 4 {
            *num = 1;
            *touched = true;
        }
        return Some(end);
    }

    for (name, length) in TYPELEN {
        if match_string(date, name) >= name.len() - 1 {
            let seconds = length.checked_mul(*num as u64)?;
            if date_overflows(seconds) {
                return None;
            }
            update_tm(tm, now, seconds as i64);
            *num = 0;
            *touched = true;
            return Some(end);
        }
    }

    if let Some((i, _)) = match_name(date, &WEEKDAY_NAMES) {
        const MAX_DAYS: i32 = i32::MAX / (24 * 60 * 60);
        // `*num` is guaranteed to be positive here
        let mut n = std::mem::take(num) - 1;
        let mut diff = tm.tm_wday - i;
        if diff <= 0 {
            n += 1;
        }
        if n > (MAX_DAYS - diff) / 7 {
            return None;
        }
        diff += 7 * n;

        update_tm(tm, now, i64::from(diff * 24 * 60 * 60));
        *touched = true;
        return Some(end);
    }

    if match_string(date, "months") >= 5 {
        update_tm(tm, now, 0); // fill in date fields if needed
        let n = tm.tm_mon - std::mem::take(num);
        tm.tm_year = tm.tm_year.wrapping_add(n.div_euclid(12));
        tm.tm_mon = n.rem_euclid(12);
        *touched = true;
        return Some(end);
    }

    if match_string(date, "years") >= 4 {
        update_tm(tm, now, 0); // fill in date fields if needed
        tm.tm_year = tm.tm_year.wrapping_sub(std::mem::take(num));
        *touched = true;
        return Some(end);
    }

    Some(end)
}

/// Returns the number of bytes consumed, or `None` if the number overflows.
fn approxidate_digit(date: &[u8], tm: &mut tm, num: &mut i32, now: i64) -> Option<usize> {
    let (number, end) = strtoumax(date);

    let c = at(date, end);
    if matches!(c, b':' | b'.' | b'/' | b'-') && isdigit(at(date, end + 1)) {
        let len = match_multi_number(number, c, date, end, tm, now);
        if len != 0 {
            return Some(len);
        }
    }

    // Accept zero-padding only for small numbers ("Dec 02", never "Dec 0002")
    if date[0] != b'0' || end <= 2 {
        *num = i32::try_from(number).ok()?;
    }
    Some(end)
}

fn approxidate_str(date: &[u8], time_sec: i64) -> (Timestamp, bool) {
    let mut number = 0;
    let mut touched = false;
    let mut tm = zero_tm();
    localtime(time_sec, &mut tm);
    let now = tm;

    tm.tm_year = -1;
    tm.tm_mon = -1;
    tm.tm_mday = -1;

    let mut rest = date;
    while let Some(&c) = rest.first().filter(|&&c| c != 0) {
        let used = if isalpha(c) {
            approxidate_alpha(rest, &mut tm, &now, &mut number, &mut touched)
        } else if isdigit(c) {
            pending_number(&mut tm, &mut number);
            touched = true;
            approxidate_digit(rest, &mut tm, &mut number, time_sec)
        } else {
            Some(1)
        };
        match used {
            Some(used) => rest = &rest[used..],
            None => return (0, true),
        }
    }
    pending_number(&mut tm, &mut number);
    (update_tm(&mut tm, &now, 0) as Timestamp, !touched)
}

/// Parses nearly anything as a date. The second value tells whether there was
/// an error, i.e. nothing in `date` was understood or a number is too large.
pub fn approxidate_careful(date: &[u8]) -> (Timestamp, bool) {
    match parse_date_basic(date) {
        Some((timestamp, _offset)) => (timestamp, false),
        None => approxidate_str(date, get_time()),
    }
}

pub fn approxidate(date: &[u8]) -> Timestamp {
    approxidate_careful(date).0
}

/// Whether the timestamp does not fit into the system's `time_t`.
pub fn date_overflows(t: Timestamp) -> bool {
    // TIME_MAX itself does not fit either
    i64::try_from(t).is_err()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `time()` of glibc reads a clock that lags behind by up to a tick.
    #[test]
    fn time_is_that_of_gettimeofday() {
        let start = crate::trace::gettimeofday().0;
        while crate::trace::gettimeofday().0 < start + 2 {
            let before = crate::trace::gettimeofday().0;
            let now = time_now();
            assert!(before <= now, "{before} {now}");
        }
    }

    // Everything that depends on the environment is in tests/date.rs.

    #[test]
    fn timezone_conversion() {
        for (tz, minutes) in [(0, 0), (-100, -60), (530, 330), (-15, -15), (1400, 840)] {
            assert_eq!(tz_to_minutes(tz), minutes);
            assert_eq!(minutes_to_tz(minutes), tz);
        }
    }

    #[test]
    fn overflow() {
        assert!(date_overflows(TIME_MAX) && date_overflows(1 << 63));
        assert!(!date_overflows(0) && !date_overflows((1 << 63) - 1));
        assert_eq!(parse_expiry_date(b"1 day 18446744073709551615 seconds ago"), None);
        assert_eq!(parse_expiry_date(b"nothing"), None);
        assert_eq!(parse_expiry_date(b"now"), Some(TIME_MAX));
        assert_eq!(parse_expiry_date(b"never"), Some(0));
    }

    #[test]
    fn formats() {
        let parse = |f: &[u8]| parse_date_format(f, || true);
        assert_eq!(parse(b"iso-strict-local").mode_type, DateModeType::Iso8601Strict);
        assert!(parse(b"local").local);
        assert_eq!(parse(b"auto:short"), DateModeType::Short.into());
        assert_eq!(parse(b"format-local:%Y").strftime_fmt, b"%Y");
    }
}
