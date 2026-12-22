//! Date tests that depend on the environment, which is why they run in one
//! process of their own and in a single test function. The tables are ported
//! from t/t0006-date.sh, which drives t/helper/test-date.c.

use gitcore::date::{
    DateMode, DateModeType, approxidate, datestamp, parse_date, parse_date_basic, parse_date_format, show_date,
    show_date_relative,
};
use gitcore::wrapper::{setenv, unsetenv};

/// arbitrary reference time: 2009-08-30 19:20:00
const NOW: i64 = 1251660000;

// (seconds ago, expected)
#[rustfmt::skip]
const RELATIVE: &[(i64, &str)] = &[
    (5, "5 seconds ago"),
    (300, "5 minutes ago"),
    (18000, "5 hours ago"),
    (432000, "5 days ago"),
    (1728000, "3 weeks ago"),
    (13000000, "5 months ago"),
    (37500000, "1 year, 2 months ago"),
    (55188000, "1 year, 9 months ago"),
    (630000000, "20 years ago"),
    (31449600, "12 months ago"),
    (62985600, "2 years ago"),
];

// (TZ, format, time, expected)
#[rustfmt::skip]
const SHOW: &[(&str, &str, &str, &str)] = &[
    ("UTC", "iso8601", "1466000000 +0200", "2016-06-15 16:13:20 +0200"),
    ("UTC", "iso8601-strict", "1466000000 +0200", "2016-06-15T16:13:20+02:00"),
    ("UTC", "iso8601-strict", "1466000000 +0000", "2016-06-15T14:13:20Z"),
    ("UTC", "rfc2822", "1466000000 +0200", "Wed, 15 Jun 2016 16:13:20 +0200"),
    ("UTC", "short", "1466000000 +0200", "2016-06-15"),
    ("UTC", "default", "1466000000 +0200", "Wed Jun 15 16:13:20 2016 +0200"),
    ("UTC", "raw", "1466000000 +0200", "1466000000 +0200"),
    ("UTC", "unix", "1466000000 +0200", "1466000000"),
    ("UTC", "iso-local", "1466000000 +0200", "2016-06-15 14:13:20 +0000"),
    ("UTC", "raw-local", "1466000000 +0200", "1466000000 +0000"),
    ("UTC", "unix-local", "1466000000 +0200", "1466000000"),
    ("UTC", "format:%z", "1466000000 +0200", "+0200"),
    ("UTC", "format-local:%z", "1466000000 +0200", "+0000"),
    ("UTC", "format:%Z", "1466000000 +0200", ""),
    ("UTC", "format-local:%Z", "1466000000 +0200", "UTC"),
    ("UTC", "format:%%z", "1466000000 +0200", "%z"),
    ("UTC", "format-local:%%z", "1466000000 +0200", "%z"),
    ("UTC", "format:%Y-%m-%d %H:%M:%S", "1466000000 +0200", "2016-06-15 16:13:20"),
    ("EST5", "format-local:%Y-%m-%d %H:%M:%S", "1466000000 +0200", "2016-06-15 09:13:20"),
    ("UTC", "format:%s", "123456789 +1234", "123456789"),
    ("UTC", "format:%s", "123456789 -1234", "123456789"),
    ("UTC", "format-local:%s", "123456789 -1234", "123456789"),
    ("UTC", "iso8601", "1466000000 -0200", "2016-06-15 12:13:20 -0200"),
    ("UTC", "iso8601-strict", "1466000000 -0200", "2016-06-15T12:13:20-02:00"),
    ("UTC", "rfc2822", "1466000000 -0200", "Wed, 15 Jun 2016 12:13:20 -0200"),
    ("UTC", "default", "1466000000 -0200", "Wed Jun 15 12:13:20 2016 -0200"),
    ("UTC", "raw", "1466000000 -0200", "1466000000 -0200"),
    ("UTC", "iso", "5758122296 -0400", "2152-06-19 18:24:56 -0400"),
    ("UTC", "iso-local", "5758122296 -0400", "2152-06-19 22:24:56 +0000"),
];

// (TZ, input, expected)
#[rustfmt::skip]
const PARSE: &[(&str, &str, &str)] = &[
    ("UTC", "2008", "bad"),
    ("UTC", "2008-02", "bad"),
    ("UTC", "2008-02-14", "bad"),
    ("UTC", "2008-02-14 20:30:45", "2008-02-14 20:30:45 +0000"),
    ("UTC", "2008-02-14 20:30:45 -0500", "2008-02-14 20:30:45 -0500"),
    ("UTC", "2008.02.14 20:30:45 -0500", "2008-02-14 20:30:45 -0500"),
    ("UTC", "20080214T20:30:45", "2008-02-14 20:30:45 +0000"),
    ("UTC", "20080214T20:30", "2008-02-14 20:30:00 +0000"),
    ("UTC", "20080214T20", "2008-02-14 20:00:00 +0000"),
    ("UTC", "20080214T203045", "2008-02-14 20:30:45 +0000"),
    ("UTC", "20080214T2030", "2008-02-14 20:30:00 +0000"),
    ("UTC", "20080214T000000.20", "2008-02-14 00:00:00 +0000"),
    ("UTC", "20080214T00:00:00.20", "2008-02-14 00:00:00 +0000"),
    ("UTC", "20080214T203045-04:00", "2008-02-14 20:30:45 -0400"),
    ("UTC", "20080214T203045 -04:00", "2008-02-14 20:30:45 -0400"),
    ("UTC", "20080214T203045.019-04:00", "2008-02-14 20:30:45 -0400"),
    ("UTC", "2008-02-14 20:30:45.019-04:00", "2008-02-14 20:30:45 -0400"),
    ("UTC", "2008-02-14 20:30:45 -0015", "2008-02-14 20:30:45 -0015"),
    ("UTC", "2008-02-14 20:30:45 -5", "2008-02-14 20:30:45 +0000"),
    ("UTC", "2008-02-14 20:30:45 -5:", "2008-02-14 20:30:45 +0000"),
    ("UTC", "2008-02-14 20:30:45 -05", "2008-02-14 20:30:45 -0500"),
    ("UTC", "2008-02-14 20:30:45 -:30", "2008-02-14 20:30:45 +0000"),
    ("UTC", "2008-02-14 20:30:45 -05:00", "2008-02-14 20:30:45 -0500"),
    ("EST5", "2008-02-14 20:30:45", "2008-02-14 20:30:45 -0500"),
    ("UTC", "Thu, 7 Apr 2005 15:14:13 -0700", "2005-04-07 15:14:13 -0700"),
    ("UTC", "1970-01-01 00:00:00", "1970-01-01 00:00:00 +0000"),
    ("UTC", "1970-01-01 00:00:00 +00", "1970-01-01 00:00:00 +0000"),
    ("UTC", "1970-01-01 00:00:00 Z", "1970-01-01 00:00:00 +0000"),
    ("UTC", "1970-01-01 00:00:00 -01", "1970-01-01 00:00:00 -0100"),
    ("UTC", "1970-01-01 00:00:00 +01", "bad"),
    ("UTC", "1970-01-01 00:00:00 +11", "bad"),
    ("UTC", "1970-01-01 00:59:59 +01", "bad"),
    ("UTC", "1970-01-01 01:00:00 +01", "1970-01-01 01:00:00 +0100"),
    ("UTC", "1970-01-01 01:00:00 +11", "bad"),
    ("UTC", "1970-01-02 00:00:00 +11", "1970-01-02 00:00:00 +1100"),
    ("UTC", "1969-12-31 23:59:59", "bad"),
    ("UTC", "1969-12-31 23:59:59 +00", "bad"),
    ("UTC", "1969-12-31 23:59:59 Z", "bad"),
    ("UTC", "1969-12-31 23:59:59 +11", "bad"),
    ("UTC", "1969-12-31 23:59:59 -11", "bad"),
    ("UTC", "@0 +0000", "1970-01-01 00:00:00 +0000"),
    ("UTC", "@99999999 +0000", "1973-03-03 09:46:39 +0000"),
    ("UTC", "99999999 +0000", "bad"),
    ("UTC", "@100000000 +0000", "1973-03-03 09:46:40 +0000"),
    ("UTC", "100000000 +0000", "1973-03-03 09:46:40 +0000"),
    ("UTC", "2099-12-31 23:59:59", "2099-12-31 23:59:59 +0000"),
    ("UTC", "2099-12-31 23:59:59 +00", "2099-12-31 23:59:59 +0000"),
    ("UTC", "2099-12-31 23:59:59 Z", "2099-12-31 23:59:59 +0000"),
    ("UTC", "2099-12-31 23:59:59 +01", "2099-12-31 23:59:59 +0100"),
    ("UTC", "2099-12-31 23:59:59 -01", "bad"),
    ("UTC", "2099-12-31 23:59:59 -11", "bad"),
    ("UTC", "2099-12-31 23:00:00 -01", "bad"),
    ("UTC", "2099-12-31 22:59:59 -01", "2099-12-31 22:59:59 -0100"),
    ("UTC", "2100-00-00 00:00:00", "bad"),
    ("UTC", "2099-12-30 00:00:00 -11", "2099-12-30 00:00:00 -1100"),
    ("UTC", "2100-00-00 00:00:00 +00", "bad"),
    ("UTC", "2100-00-00 00:00:00 Z", "bad"),
    ("UTC", "2100-00-00 00:00:00 -11", "bad"),
    ("UTC", "2100-00-00 00:00:00 +11", "bad"),
];

// (offset of the current time, input, expected)
#[rustfmt::skip]
const APPROXIDATE: &[(i64, &str, &str)] = &[
    (0, "now", "2009-08-30 19:20:00"),
    (0, "today", "2009-08-30 00:00:00"),
    (0, "5 seconds ago", "2009-08-30 19:19:55"),
    (0, "5.seconds.ago", "2009-08-30 19:19:55"),
    (0, "10.minutes.ago", "2009-08-30 19:10:00"),
    (0, "yesterday", "2009-08-29 19:20:00"),
    (0, "3.days.ago", "2009-08-27 19:20:00"),
    (0, "12:34:56.3.days.ago", "2009-08-27 12:34:56"),
    (0, "3.weeks.ago", "2009-08-09 19:20:00"),
    (0, "3.months.ago", "2009-05-30 19:20:00"),
    (0, "2.years.3.months.ago", "2007-05-30 19:20:00"),
    (0, "6am yesterday", "2009-08-29 06:00:00"),
    (0, "6pm yesterday", "2009-08-29 18:00:00"),
    (0, "3:00", "2009-08-30 03:00:00"),
    (0, "15:00", "2009-08-30 15:00:00"),
    (0, "noon today", "2009-08-30 12:00:00"),
    (-43200, "today at noon", "2009-08-30 12:00:00"),
    (129600, "noon today", "2009-09-01 12:00:00"),
    (0, "noon yesterday", "2009-08-29 12:00:00"),
    (-43200, "noon yesterday", "2009-08-29 12:00:00"),
    (0, "last Friday at noon", "2009-08-28 12:00:00"),
    (-43200, "last Friday at noon", "2009-08-28 12:00:00"),
    (0, "tea last saturday", "2009-08-29 17:00:00"),
    (-43200, "tea last saturday", "2009-08-29 17:00:00"),
    (0, "January 5th noon pm", "2009-01-05 12:00:00"),
    (-43200, "January 5th noon pm", "2009-01-05 12:00:00"),
    (0, "January 5th today pm", "2009-01-30 12:00:00"),
    (0, "10am noon", "2009-08-29 12:00:00"),
    (0, "January 5th yesterday", "2009-01-29 19:20:00"),
    (172800, "January 5th yesterday", "2008-12-31 19:20:00"),
    (0, "last tuesday", "2009-08-25 19:20:00"),
    (0, "July 5th", "2009-07-05 19:20:00"),
    (0, "06/05/2009", "2009-06-05 19:20:00"),
    (0, "06.05.2009", "2009-05-06 19:20:00"),
    (0, "Jan 5 today", "2009-01-30 00:00:00"),
    (0, "Jun 6, 5AM", "2009-06-06 05:00:00"),
    (0, "5AM Jun 6", "2009-06-06 05:00:00"),
    (0, "6AM, June 7, 2009", "2009-06-07 06:00:00"),
    (0, "2008-12-01", "2008-12-01 19:20:00"),
    (0, "2009-12-01", "2009-12-01 19:20:00"),
    (0, "2000 +0000", "2000-08-30 19:20:00"),
    (0, "@2000 +0000", "1970-01-01 00:33:20"),
];

// (seconds ago, expected)
#[rustfmt::skip]
const HUMAN: &[(i64, &str)] = &[
    (18000, "5 hours ago"),
    (432000, "Tue Aug 25 19:20"),
    (1728000, "Mon Aug 10 19:20"),
    (13000000, "Thu Apr 2 08:13"),
    (31449600, "Aug 31 2008"),
    (37500000, "Jun 22 2008"),
    (55188000, "Dec 1 2007"),
    (630000000, "Sep 13 1989"),
];

fn set_now(now: i64) {
    setenv("GIT_TEST_DATE_NOW", now.to_string().as_bytes());
}

fn set_tz(tz: &str) {
    setenv("TZ", tz.as_bytes());
    unsafe extern "C" {
        fn tzset();
    }
    // SAFETY: this process only runs a single test.
    unsafe { tzset() };
}

fn show(time: u64, tz: i32, mode: &DateMode) -> String {
    String::from_utf8(show_date(time, tz, mode)).unwrap()
}

#[test]
fn dates() {
    let iso = DateMode::from(DateModeType::Iso8601);
    let at = |ago: i64| u64::try_from(NOW - ago).unwrap();
    set_now(NOW);
    set_tz("UTC");

    for &(ago, expect) in RELATIVE {
        let mut buf = Vec::new();
        show_date_relative(at(ago), &mut buf);
        assert_eq!(String::from_utf8(buf).unwrap(), expect);
    }
    for &(ago, expect) in HUMAN {
        assert_eq!(show(at(ago), 0, &DateModeType::Human.into()), expect);
    }

    for &(tz, format, time, expect) in SHOW {
        set_tz(tz);
        let (time, zone) = time.split_once(' ').unwrap();
        let mode = parse_date_format(format.as_bytes(), || false);
        assert_eq!(show(time.parse().unwrap(), zone.parse().unwrap(), &mode), expect, "{format} {time}");
    }

    for &(tz, input, expect) in PARSE {
        set_tz(tz);
        let mut buf = Vec::new();
        let got = if parse_date(input.as_bytes(), &mut buf) {
            let buf = String::from_utf8(buf).unwrap();
            let (time, zone) = buf.split_once(' ').unwrap();
            show(time.parse().unwrap(), zone.parse().unwrap(), &iso)
        } else {
            "bad".into()
        };
        assert_eq!(got, expect, "{input}");
    }

    set_tz("UTC");
    for &(offset, input, expect) in APPROXIDATE {
        set_now(NOW + offset);
        assert_eq!(show(approxidate(input.as_bytes()), 0, &iso), format!("{expect} +0000"), "{input}");
    }
    set_now(NOW);
    assert_eq!(approxidate(b"Jan 1 2099 4000 weeks ago"), 1651778400);

    // Without an override the clock counts.
    unsetenv("GIT_TEST_DATE_NOW");
    set_tz("EST5");
    let mut stamp = b"@".to_vec();
    datestamp(&mut stamp);
    assert!(stamp.ends_with(b" -0500"));
    let (time, offset) = parse_date_basic(&stamp).unwrap();
    assert_eq!(offset, -300);
    assert!(approxidate(b"now").abs_diff(time) < 60);

    // Formats that produce nothing, or more than fits the initial buffer.
    let format = |f: &str| show(0, 0, &parse_date_format(f.as_bytes(), || false));
    assert_eq!(format("format:"), "");
    assert_eq!(format("format:%Z"), "");
    assert_eq!(format(&format!("format:{}", "%Y".repeat(500))), "1970".repeat(500));
}
