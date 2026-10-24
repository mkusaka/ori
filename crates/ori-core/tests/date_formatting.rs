use ori_core::date::{Date, format_date_with_tz, parse_with_tz};

const NOW: i64 = 1_251_660_000;

fn show(mode: &str, source: &str, expected: &str, tz: &str) {
    let date = parse_with_tz(source, "UTC").unwrap();
    assert_eq!(
        format_date_with_tz(date, mode, NOW, tz).unwrap(),
        expected,
        "mode={mode}"
    );
}

#[test]
fn formats_git_t0006_modes_and_aliases() {
    for (mode, source, expected) in [
        ("iso8601", "1466000000 +0200", "2016-06-15 16:13:20 +0200"),
        ("iso", "1466000000 +0200", "2016-06-15 16:13:20 +0200"),
        (
            "iso8601-strict",
            "1466000000 +0200",
            "2016-06-15T16:13:20+02:00",
        ),
        (
            "iso-strict",
            "1466000000 +0200",
            "2016-06-15T16:13:20+02:00",
        ),
        ("iso8601-strict", "1466000000 +0000", "2016-06-15T14:13:20Z"),
        (
            "rfc2822",
            "1466000000 +0200",
            "Wed, 15 Jun 2016 16:13:20 +0200",
        ),
        ("rfc", "1466000000 +0200", "Wed, 15 Jun 2016 16:13:20 +0200"),
        ("short", "1466000000 +0200", "2016-06-15"),
        (
            "default",
            "1466000000 +0200",
            "Wed Jun 15 16:13:20 2016 +0200",
        ),
        ("raw", "1466000000 +0200", "1466000000 +0200"),
        ("unix", "1466000000 +0200", "1466000000"),
        ("iso-local", "1466000000 +0200", "2016-06-15 14:13:20 +0000"),
        ("raw-local", "1466000000 +0200", "1466000000 +0000"),
        ("unix-local", "1466000000 +0200", "1466000000"),
        ("local", "1466000000 +0200", "Wed Jun 15 14:13:20 2016"),
    ] {
        show(mode, source, expected, "UTC");
    }
}

#[test]
fn formats_posix_t0006_custom_strftime_cases() {
    for (mode, source, expected, tz) in [
        ("format:%z", "1466000000 +0200", "+0200", "UTC"),
        ("format-local:%z", "1466000000 +0200", "+0000", "UTC"),
        ("format:%Z", "1466000000 +0200", "", "UTC"),
        ("format-local:%Z", "1466000000 +0200", "UTC", "UTC"),
        ("format:%%z", "1466000000 +0200", "%z", "UTC"),
        ("format-local:%%z", "1466000000 +0200", "%z", "UTC"),
        (
            "format:%Y-%m-%d %H:%M:%S",
            "1466000000 +0200",
            "2016-06-15 16:13:20",
            "UTC",
        ),
        (
            "format-local:%Y-%m-%d %H:%M:%S",
            "1466000000 +0200",
            "2016-06-15 09:13:20",
            "EST5",
        ),
        ("format:%s", "123456789 +1234", "123456789", "UTC"),
        ("format:%s", "123456789 -1234", "123456789", "UTC"),
        ("format-local:%s", "123456789 -1234", "123456789", "EST5"),
    ] {
        show(mode, source, expected, tz);
    }
}

#[test]
fn formats_negative_and_64_bit_timestamps() {
    for (mode, source, expected) in [
        ("iso8601", "1466000000 -0200", "2016-06-15 12:13:20 -0200"),
        (
            "iso8601-strict",
            "1466000000 -0200",
            "2016-06-15T12:13:20-02:00",
        ),
        (
            "rfc2822",
            "1466000000 -0200",
            "Wed, 15 Jun 2016 12:13:20 -0200",
        ),
        (
            "default",
            "1466000000 -0200",
            "Wed Jun 15 12:13:20 2016 -0200",
        ),
        ("raw", "1466000000 -0200", "1466000000 -0200"),
    ] {
        show(mode, source, expected, "UTC");
    }
    show(
        "iso",
        "5758122296 -0400",
        "2152-06-19 18:24:56 -0400",
        "UTC",
    );
    show(
        "iso-local",
        "5758122296 -0400",
        "2152-06-19 22:24:56 +0000",
        "UTC",
    );
    show(
        "rfc2822",
        "1112886853 +0000",
        "Thu, 7 Apr 2005 15:14:13 +0000",
        "UTC",
    );
}

#[test]
fn formats_t0006_relative_and_human_cases() {
    for (elapsed, expected) in [
        (18_000, "5 hours ago"),
        (432_000, "Tue Aug 25 19:20"),
        (1_728_000, "Mon Aug 10 19:20"),
        (13_000_000, "Thu Apr 2 08:13"),
        (31_449_600, "Aug 31 2008"),
        (37_500_000, "Jun 22 2008"),
        (55_188_000, "Dec 1 2007"),
        (630_000_000, "Sep 13 1989"),
    ] {
        let date = Date::new(NOW - elapsed, 0);
        assert_eq!(
            format_date_with_tz(date, "human", NOW, "UTC").unwrap(),
            expected
        );
    }
}

#[test]
fn formats_strftime_c_locale_directives() {
    let date = parse_with_tz("2016-06-15 16:13:20 +0200", "UTC").unwrap();
    assert_eq!(
        format_date_with_tz(
            date,
            "format:%a %A %b %B %d %e %H %I %j %m %M %p %S %w %y %Y %%",
            NOW,
            "UTC"
        )
        .unwrap(),
        "Wed Wednesday Jun June 15 15 16 04 167 06 13 PM 20 3 16 2016 %"
    );
}
