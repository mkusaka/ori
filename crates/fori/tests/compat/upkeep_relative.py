"""Compare relative collection and reflog boundaries at an exact reference clock."""
import argparse
from datetime import datetime
from pathlib import Path
from tempfile import TemporaryDirectory

from overlap import FORI, GIT, Repo, check
from upkeep_cutoffs import collect_objects, physical
from upkeep_faults import locks, private_stamp, receipts, verify
from upkeep_gc_limits import packed


CUT = 1750000100
DAY = 86400
GC = ['gc', '--no-detach', '--quiet']
TASK = ['maintenance', 'run', '--no-detach', '--quiet']
EXPIRE = ['reflog', 'expire', '--expire-unreachable=never', 'main']
# In New York both limits resolve to CUT. The month uses the starting winter
# offset; the weekday uses the summer offset after subtracting elapsed days.
WINTER_CLOCKS = (
    ('winter-month', 'six.months.ago.10:08:20', '2025-12-15T16:00:00-05:00'),
    ('winter-weekday', '21.Sundays.ago.11:08:20', '2025-11-09T16:00:00-05:00'),
    ('winter-compound', '21.weeks.4.hours.ago.11:08:20', '2025-11-09T16:00:00-05:00'),
    ('leading-winter-weekday', '10:08:20 21.Sundays.ago', '2025-11-09T16:00:00-05:00'),
    ('leading-winter-month', '10:08:20 AM six months ago', '2025-12-15T16:00:00-05:00'),
    ('pair-winter-hours', '6 months 5 hours', '2025-12-15T15:08:20-05:00'),
    ('pair-winter-months', 'five.months.one.month.ago', '2025-12-15T10:08:20-05:00'),
    ('pair-winter-first', 'five hours six months', '2025-12-15T15:08:20-05:00'),
    # A trailing clock uses the winter offset only if the last step is a calendar change.
    ('timed-winter-elapsed', '6 months 5 hours 11:08:20', '2025-12-15T15:08:20-05:00'),
    ('timed-winter-calendar', '5 hours 6 months 10:08:20', '2025-12-15T15:08:20-05:00'),
    ('timed-winter-repeat', 'one.month.five.months.ago.10:08:20', '2025-12-15T15:08:20-05:00'),
    ('timed-winter-leading', '3:08:20 PM 6 months 5 hours', '2025-12-15T16:00:00-05:00'),
    ('timed-winter-reverse', '3:08:20 PM 5 hours 6 months', '2025-12-15T16:00:00-05:00'),
)


def objects(base, seed, table):
    # A prune cutoff is inclusive. The youngest object must remain publishable.
    stamps = [CUT - 1, CUT, CUT + 1]
    for case, age, command in (
        ('numeric', 9 * DAY, ['prune', '--expire=9.days.ago']),
        ('words', 9 * DAY, ['prune', '--expire=one week two days ago']),
        ('last', 7 * DAY, ['prune', '--expire', 'last.week']),
        ('caps', 2 * DAY, ['prune', '--expire=TWO DAYS AGO']),
        ('yesterday', DAY, ['prune', '--expire=yesterday']),
        ('hours', 3600, ['prune', '--expire=10 Minutes 50 minutes ago']),
        ('gc', 9 * DAY, [*GC, '--prune=one.week.2.days.ago']),
        ('gc-config', 9 * DAY, ['-c', 'gc.pruneExpire=Nine Days Ago', *GC]),
        ('task', 9 * DAY, ['-c', 'gc.pruneExpire=LAST WEEK TWO DAYS', *TASK, '--task=gc']),
        ('date-gc', 8 * DAY, [*GC, '--prune=06-15-2025']),
        ('clock-gc', 3600, [*GC, '--prune=10:08:20']),
        ('compound-prune', DAY + 3600, ['prune', '--expire=1 day 1 hour 10:08:20']),
        ('compound-gc', 9 * DAY, [*GC, '--prune=one week two days ago 10:08:20 AM']),
        ('compound-task', 2 * DAY, ['-c', 'gc.pruneExpire=2.days.3.hours.ago.10:08:20', *TASK, '--task=gc']),
        ('leading-prune', DAY + 3600, ['prune', '--expire=11:08:20 1 day 1 hour ago']),
        ('leading-gc', 9 * DAY, [*GC, '--prune=10:08:20am one week two days ago']),
        ('leading-task', 2 * DAY, ['-c', 'gc.pruneExpire=1:08:20 PM 2.days.3.hours.ago', *TASK, '--task=gc']),
        ('clock-first-weekday', 14 * DAY, ['prune', '--expire=10:08:20 two Sundays']),
        ('clock-first-month', 30 * DAY, [*GC, '--prune=10:08:20am one month ago']),
        ('clock-first-year', 365 * DAY, ['-c', 'gc.pruneExpire=10:08:20 AM last.year', *TASK, '--task=gc']),
        ('clock-task', DAY, ['-c', 'gc.pruneExpire=yesterday 10:08:20am', *TASK, '--task=gc']),
        ('date-task', 8 * DAY, ['-c', 'gc.pruneExpire=06-15-2025', *TASK, '--task=gc']),
        ('weekday-gc', 7 * DAY, [*GC, '--prune=last Sunday']),
        ('weekday-clock', 7 * DAY + 60, ['prune', '--expire=last Sunday 10:08:20']),
        ('month-clock', 30 * DAY + 60, [*GC, '--prune=one month ago 10:08:20 AM']),
        ('year-clock', 365 * DAY + 60, ['-c', 'gc.pruneExpire=last year 10:08:20', *TASK, '--task=gc']),
        ('weekday-task', 8 * DAY, ['-c', 'gc.pruneExpire=2.sundays.ago', *TASK, '--task=gc']),
    ):
        results = [collect_objects(base / f'{case}-{i}', seed, table, tool, command, stamps, clock=CUT + age)
                   for i, tool in enumerate((GIT, FORI))]
        check(results[0] == results[1], (case, 'different late publication'))
        print('PASS relative collection', case, flush=True)


def timestamp(date):
    return int(datetime.fromisoformat(date).timestamp())


def calendar(base, seed, table):
    # Expected dates are independent of the host's current month and time zone.
    for case, zone, now, then, age in (
        ('midnight', 'UTC', '2025-06-15T09:08:20+00:00', '2025-06-15T00:00:00+00:00', 'midnight'),
        ('today', 'Asia/Tokyo', '2025-06-16T00:00:01+09:00', '2025-06-16T00:00:00+09:00', 'TODAY'),
        ('before-noon', 'UTC', '2025-06-15T11:59:59+00:00', '2025-06-14T12:00:00+00:00', 'Noon'),
        ('at-noon', 'UTC', '2025-06-15T12:00:00+00:00', '2025-06-15T12:00:00+00:00', 'noon'),
        ('before-tea', 'UTC', '2025-01-01T16:59:59+00:00', '2024-12-31T17:00:00+00:00', 'TEA'),
        ('after-tea', 'UTC', '2025-06-15T17:00:01+00:00', '2025-06-15T17:00:00+00:00', 'tea'),
        ('future', 'UTC', '2025-06-15T11:59:59+00:00', '2025-06-15T12:00:00+00:00', '12:00'),
        ('explicit-day', 'UTC', '2025-06-15T10:08:20+00:00', '2025-06-15T12:00:00+00:00', 'today noon'),
        ('am', 'Asia/Kolkata', '2025-06-15T10:08:20+05:30', '2025-06-15T00:00:00+05:30', '12am'),
        ('pm', 'UTC', '2025-06-15T11:59:59+00:00', '2025-06-15T12:00:00+00:00', '12 PM'),
        ('hour', 'UTC', '2025-06-15T12:00:00+00:00', '2025-06-15T03:05:00+00:00', '3:05'),
        ('seconds', 'UTC', '2025-06-15T01:00:00+00:00', '2025-06-15T23:59:59+00:00', '11:59:59pm'),
        ('leap-clock', 'UTC', '2024-03-01T15:08:20+00:00', '2024-02-29T01:02:03+00:00', 'Yesterday 1:02:03 AM'),
        ('spring-noon', 'America/New_York', '2025-03-09T10:00:00-04:00', '2025-03-08T11:00:00-05:00', 'noon'),
        ('spring-day', 'America/New_York', '2025-03-09T10:00:00-04:00', '2025-03-08T12:00:00-05:00', 'yesterday noon'),
        ('fall-tea', 'America/New_York', '2025-11-02T10:00:00-05:00', '2025-11-01T18:00:00-04:00', 'tea'),
        ('fall-day', 'America/New_York', '2025-11-02T10:00:00-05:00', '2025-11-01T17:00:00-04:00', 'yesterday tea'),
        ('age-midnight', 'UTC', '2025-06-15T10:01:00+00:00', '2025-05-25T00:00:00+00:00', '3 weeks ago 00:00'),
        ('age-name', 'UTC', '2025-06-15T10:01:00+00:00', '2025-06-14T12:00:00+00:00', 'one day noon'),
        ('age-hour', 'UTC', '2025-06-15T00:01:00+00:00', '2025-06-14T23:59:59+00:00', '2 hours 11:59:59 PM'),
        ('age-week', 'UTC', '2025-06-15T10:01:00+00:00', '2025-06-08T15:00:00+00:00', 'last week 3pm'),
        ('age-minute', 'UTC', '2025-06-15T00:00:59+00:00', '2025-06-14T17:00:00+00:00', 'one minute tea'),
        ('age-dst', 'America/New_York', '2025-03-09T11:00:00-04:00', '2025-03-08T12:00:00-05:00', '24 hours noon'),
        ('dotted-fixed', 'UTC', '2025-06-15T10:01:00+00:00', '2025-05-25T12:00:00+00:00', '3.weeks.ago.noon'),
        ('dotted-hour', 'UTC', '2025-06-15T00:01:00+00:00', '2025-06-14T23:59:59+00:00', '2.hours.11:59:59 PM'),
        ('age-caps', 'UTC', '2025-06-15T10:01:00+00:00', '2025-06-08T12:00:00+00:00', '1 WEEK AGO NOON'),
        ('compound', 'UTC', '2025-06-16T15:08:20+00:00', '2025-06-15T12:00:00+00:00', '1 day 1 hour 12:00'),
        ('compound-named', 'UTC', '2025-06-24T08:00:00+00:00', '2025-06-15T12:00:00+00:00',
         'one week two days ago noon'),
        ('compound-roll', 'UTC', '2025-06-16T00:01:00+00:00', '2025-06-14T17:00:00+00:00',
         'one.day.1.minute.one.second.ago.tea'),
        ('compound-equal', 'UTC', '2025-06-16T00:01:01+00:00', '2025-06-15T00:00:00+00:00',
         'one day 1 minute 1 second midnight'),
        ('compound-words', 'UTC', '2025-06-16T11:00:00+00:00', '2025-06-15T15:00:00+00:00',
         'one second two minutes THREE hours last day 3 pm'),
        ('compound-leap', 'Asia/Tokyo', '2024-03-01T00:15:00+09:00', '2024-02-29T23:59:59+09:00',
         '10 minutes 6 minutes 11:59:59PM'),
        ('compound-spring', 'America/New_York', '2025-03-10T00:30:00-04:00', '2025-03-08T12:00:00-05:00',
         '23 hours 31 minutes noon'),
        ('leading', 'UTC', '2025-06-16T15:08:20+00:00', '2025-06-15T11:00:00+00:00', '12:00 1 day 1 hour ago'),
        ('leading-noon', 'UTC', '2025-06-16T11:00:00+00:00', '2025-06-15T12:00:00+00:00', 'noon one day'),
        ('leading-tea', 'UTC', '2025-06-16T11:00:00+00:00', '2025-06-16T15:30:00+00:00', 'TEA 90 minutes'),
        ('leading-leap', 'Asia/Tokyo', '2024-03-01T00:15:00+09:00', '2024-02-29T23:59:59+09:00',
         'midnight one second ago'),
        ('leading-spring', 'America/New_York', '2025-03-09T09:30:00-04:00', '2025-03-08T11:00:00-05:00',
         '12:00 1 day ago'),
        ('leading-fall', 'America/New_York', '2025-11-02T10:15:00-05:00', '2025-11-01T13:00:00-04:00',
         '12 PM 1 day ago'),
        ('leading-am', 'UTC', '2025-06-16T10:00:00+00:00', '2025-06-16T01:30:00+00:00', '3 AM 1 hour 30 minutes'),
        ('compound-fall', 'America/New_York', '2025-11-03T00:30:00-05:00', '2025-11-02T02:00:00-05:00',
         '24 HOURS 31 MINUTES AGO 3 AM'),
        ('clock-first-noon', 'UTC', '2025-03-31T09:00:00+00:00', '2025-03-02T12:00:00+00:00', 'noon last month'),
        ('clock-first-numeric', 'UTC', '2025-03-31T09:00:00+00:00', '2025-03-03T12:00:00+00:00', '12:00 1 month'),
        ('clock-first-at-noon', 'UTC', '2025-03-31T12:00:00+00:00', '2025-03-03T12:00:00+00:00', 'NOON last month'),
        ('clock-first-pm', 'UTC', '2025-03-31T09:00:00+00:00', '2025-03-03T15:00:00+00:00', '3 PM last month'),
        ('clock-first-tea', 'UTC', '2025-03-31T09:00:00+00:00', '2024-03-30T17:00:00+00:00', 'tea last year'),
        ('clock-first-leap', 'Asia/Tokyo', '2024-02-29T23:59:59+09:00', '2023-03-01T00:00:00+09:00',
         'midnight one year'),
        ('clock-first-january', 'UTC', '2025-01-01T09:00:00+00:00', '2024-12-01T17:00:00+00:00', 'tea 1 month'),
        ('clock-first-sunday', 'UTC', '2025-06-15T09:00:00+00:00', '2025-06-01T15:00:00+00:00', '3 PM two Sundays'),
        ('clock-first-yesterday', 'UTC', '2025-06-15T09:00:00+00:00', '2025-06-14T12:00:00+00:00',
         '12:00 yesterday'),
        ('clock-first-spring', 'America/New_York', '2025-03-09T11:00:00-04:00', '2025-03-02T11:00:00-05:00',
         'noon last Sun'),
        ('clock-first-fall', 'America/New_York', '2025-11-02T11:00:00-05:00', '2025-10-26T13:00:00-04:00',
         'noon last Sun'),
        ('clock-first-midnight', 'America/New_York', '2025-03-09T11:00:00-04:00', '2025-03-06T23:00:00-05:00',
         'midnight last Friday'),
        ('clock-first-spring-month', 'America/New_York', '2025-03-09T11:00:00-04:00', '2025-02-08T11:00:00-05:00',
         'noon last month'),
        ('clock-first-fall-year', 'America/New_York', '2025-11-02T11:00:00-05:00', '2024-11-01T18:00:00-04:00',
         'tea last year'),
        ('date-midnight', 'UTC', '2025-06-23T00:00:00+00:00', '2025-06-15T00:00:00+00:00', '06-15-2025'),
        ('date-end', 'UTC', '2025-06-23T23:59:59+00:00', '2025-06-15T23:59:59+00:00', '06-15-2025'),
        ('date-local', 'Asia/Tokyo', '2025-06-16T00:01:02+09:00', '2025-06-16T00:01:02+09:00', '2025-06-16'),
        ('date-leap', 'Asia/Kolkata', '2025-03-31T16:00:02+05:30', '2024-02-29T16:00:02+05:30', '2024-02-29'),
        ('date-slash', 'UTC', '2025-06-30T10:15:20+00:00', '2025-03-04T10:15:20+00:00', '03/04/2025'),
        ('date-dot', 'UTC', '2025-06-30T10:15:20+00:00', '2025-04-03T10:15:20+00:00', '03.04.2025'),
        ('date-dst', 'America/New_York', '2025-06-15T12:00:00-04:00', '2025-01-12T11:00:00-05:00', '2025-01-12'),
        ('same-day', 'UTC', '2025-06-15T15:08:20+00:00', '2025-06-08T15:08:20+00:00', 'Last.SUN'),
        ('previous-day', 'UTC', '2025-06-15T15:08:20+00:00', '2025-06-14T15:08:20+00:00', 'one Saturday'),
        ('next-day', 'UTC', '2025-06-15T15:08:20+00:00', '2025-06-09T15:08:20+00:00', 'last mon'),
        ('second', 'UTC', '2025-06-15T15:08:20+00:00', '2025-06-03T15:08:20+00:00', 'two Tuesdays ago'),
        ('local', 'Asia/Tokyo', '2025-06-16T00:15:00+09:00', '2025-06-15T00:15:00+09:00', 'last Sunday'),
        ('spring', 'America/New_York', '2025-03-10T12:00:00-04:00', '2025-03-07T11:00:00-05:00', 'last Friday'),
        ('fall', 'America/New_York', '2025-11-03T12:00:00-05:00', '2025-10-30T13:00:00-04:00', '1.THURSDAY'),
        ('third', 'UTC', '2025-06-15T15:08:20+00:00', '2025-05-28T15:08:20+00:00', '03 Wed ago'),
        ('dotted-day', 'UTC', '2025-06-15T09:08:20+00:00', '2025-06-08T12:00:00+00:00', 'last.Sun.noon'),
        ('dotted-count', 'UTC', '2025-06-15T09:08:20+00:00', '2025-06-01T13:00:00+00:00', '2.Sun.13:00'),
        ('same-noon', 'UTC', '2025-06-15T09:08:20+00:00', '2025-06-08T12:00:00+00:00', 'last Sun noon'),
        ('second-tea', 'UTC', '2025-06-15T09:08:20+00:00', '2025-06-03T17:00:00+00:00', 'two Tuesdays tea'),
        ('third-am', 'UTC', '2025-06-15T09:08:20+00:00', '2025-05-28T00:00:00+00:00', '03 Wed ago 12 AM'),
        ('weekday-ago', 'UTC', '2025-06-15T15:08:20+00:00', '2025-06-02T17:00:00+00:00', '2 Mondays AGO 5 PM'),
        # A weekday subtracts elapsed days before applying the clock. The local
        # date after subtraction can differ from the requested weekday.
        ('spring-clock', 'America/New_York', '2025-03-10T00:20:00-04:00', '2025-03-08T10:00:00-05:00',
         'last Sunday 10:00'),
        ('fall-clock', 'America/New_York', '2025-11-03T23:20:00-05:00', '2025-11-01T10:00:00-04:00',
         'last Friday 10:00'),
        ('spring-zone', 'America/New_York', '2025-03-10T12:00:00-04:00', '2025-03-07T12:00:00-05:00',
         'one Friday noon'),
        ('fall-zone', 'America/New_York', '2025-11-03T12:00:00-05:00', '2025-10-30T17:00:00-04:00',
         '1 Thursday tea'),
        # Before noon, only an initial month or year uses the previous named clock.
        ('timed-elapsed', 'UTC', '2025-03-01T09:00:00+00:00', '2025-01-28T12:00:00+00:00', 'noon 1 day 1 month'),
        ('timed-calendar', 'UTC', '2025-03-01T09:00:00+00:00', '2025-01-27T12:00:00+00:00', 'noon 1 month 1 day'),
        ('timed-numeric', 'UTC', '2025-03-01T09:00:00+00:00', '2025-01-31T12:00:00+00:00', '12:00 1 month 1 day'),
        ('timed-after', 'UTC', '2025-03-01T09:00:00+00:00', '2025-01-31T12:00:00+00:00', '1 month 1 day noon'),
        ('timed-tea', 'UTC', '2025-03-31T09:00:00+00:00', '2024-03-01T17:00:00+00:00', 'tea 1 year 1 month'),
        ('timed-tea-last', 'UTC', '2025-03-31T09:00:00+00:00', '2024-03-02T17:00:00+00:00', '1 year 1 month tea'),
        ('timed-repeat', 'UTC', '2025-03-31T09:00:00+00:00', '2025-02-03T10:08:20+00:00',
         '1.month.1.month.ago.10:08:20'),
        ('timed-leap', 'UTC', '2024-02-29T23:59:59+00:00', '2023-02-01T00:00:00+00:00', 'midnight one year one month'),
        ('timed-leap-reverse', 'UTC', '2024-02-29T23:59:59+00:00', '2023-01-29T00:00:00+00:00',
         '1 month 1 year midnight'),
        ('timed-spring', 'America/New_York', '2025-04-09T12:00:00-04:00', '2025-03-08T12:00:00-05:00',
         '1 month 1 day noon'),
        ('timed-spring-reverse', 'America/New_York', '2025-04-09T12:00:00-04:00', '2025-03-08T11:00:00-05:00',
         '1 day 1 month noon'),
        ('timed-fall', 'America/New_York', '2025-12-02T12:00:00-05:00', '2025-11-01T12:00:00-04:00',
         '1 month 1 day noon'),
        ('timed-fall-reverse', 'America/New_York', '2025-12-02T12:00:00-05:00', '2025-11-01T13:00:00-04:00',
         '1 day 1 month noon'),
        ('timed-gap-replaced', 'America/New_York', '2025-04-10T02:30:00-04:00', '2025-03-09T12:00:00-04:00',
         '1 day 1 month noon'),
        ('timed-fold-replaced', 'America/New_York', '2025-12-03T01:30:00-05:00', '2025-11-02T12:00:00-05:00',
         '1 day 1 month noon'),
        ('timed-prune', 'UTC', '2025-06-15T15:08:20+00:00', '2025-05-14T12:00:00+00:00', '1 day 1 month noon'),
        ('timed-gc', 'UTC', '2025-06-15T15:08:20+00:00', '2024-06-14T15:00:00+00:00', '3pm 1 year 1 day'),
        ('timed-task', 'UTC', '2025-06-15T15:08:20+00:00', '2025-05-13T12:00:00+00:00', '1 month 2 days noon'),
        ('timed-midnight', 'UTC', '2025-06-15T15:08:20+00:00', '2025-05-14T00:00:00+00:00',
         'one month 24 hours midnight'),
        ('timed-week', 'UTC', '2025-06-15T15:08:20+00:00', '2025-05-01T15:00:00+00:00', '1 month 2 weeks 3pm'),
        ('timed-hour', 'UTC', '2025-06-15T15:08:20+00:00', '2025-05-15T11:00:00+00:00', '12:00 last month 1 hour'),
        ('timed-pm', 'UTC', '2025-06-15T15:08:20+00:00', '2024-05-15T15:00:00+00:00', '3 PM 1 year 1 month'),
        ('timed-months', 'UTC', '2025-06-15T15:08:20+00:00', '2025-04-14T12:00:00+00:00', '1 day 2 months noon'),
        # Each calendar step normalizes independently. Do not merge or reorder the two fields.
        ('pair-repeat', 'UTC', '2025-03-31T09:00:00+00:00', '2025-02-03T09:00:00+00:00', '1 month 1 month'),
        ('pair-combined', 'UTC', '2025-03-31T09:00:00+00:00', '2025-01-31T09:00:00+00:00', '2 months'),
        ('pair-year-month', 'UTC', '2025-03-31T09:00:00+00:00', '2024-03-02T09:00:00+00:00', 'one year one month'),
        ('pair-month-year', 'UTC', '2025-03-31T09:00:00+00:00', '2024-03-03T09:00:00+00:00', '1.month.1.year.ago'),
        ('pair-leap', 'UTC', '2024-02-29T12:00:00+00:00', '2023-02-01T12:00:00+00:00', 'LAST year one month'),
        ('pair-leap-reverse', 'UTC', '2024-02-29T12:00:00+00:00', '2023-01-29T12:00:00+00:00', '01 month 1 year'),
        ('pair-day-first', 'UTC', '2025-03-01T12:00:00+00:00', '2025-01-28T12:00:00+00:00', 'one day last month'),
        ('pair-day-last', 'UTC', '2025-03-01T12:00:00+00:00', '2025-01-31T12:00:00+00:00', '1 month 1 day'),
        ('pair-week', 'Asia/Tokyo', '2025-03-01T00:15:00+09:00', '2025-01-25T00:15:00+09:00', '1.month.1.week'),
        ('pair-minute', 'Asia/Kolkata', '2025-03-01T00:01:00+05:30', '2025-01-28T23:59:00+05:30', '2 minutes 1 month'),
        ('pair-second', 'UTC', '2025-03-01T00:00:00+00:00', '2025-01-31T23:59:59+00:00', 'last month 1 second'),
        ('pair-spring', 'America/New_York', '2025-04-09T12:00:00-04:00', '2025-03-08T11:00:00-05:00',
         'one month 24 hours'),
        ('pair-fall', 'America/New_York', '2025-12-02T12:00:00-05:00', '2025-11-01T13:00:00-04:00',
         'one month one day'),
        ('pair-prune', 'UTC', '2025-06-15T15:08:20+00:00', '2025-05-13T15:08:20+00:00', 'one month two days'),
        ('pair-gc', 'UTC', '2025-06-15T15:08:20+00:00', '2024-05-15T15:08:20+00:00', 'one year one month'),
        ('pair-task', 'UTC', '2025-06-15T15:08:20+00:00', '2025-05-14T15:08:20+00:00', '1 month 24 hours'),
        ('pair-before', 'UTC', '2025-06-15T15:08:20+00:00', '2025-04-14T15:08:20+00:00', '1 day 2 months ago'),
        ('common', 'UTC', '2025-03-31T12:23:34+00:00', '2025-03-03T12:23:34+00:00', '1.month.ago'),
        ('leap', 'UTC', '2024-03-31T12:23:34+00:00', '2024-03-02T12:23:34+00:00', 'last month'),
        ('leap-day', 'UTC', '2024-02-29T12:23:34+00:00', '2023-03-01T12:23:34+00:00', 'ONE YEAR AGO'),
        ('year-roll', 'Asia/Tokyo', '2025-01-01T00:15:00+09:00', '2024-12-01T00:15:00+09:00', 'one month'),
        ('thirteen', 'UTC', '2025-03-29T09:00:00+00:00', '2024-02-29T09:00:00+00:00', '13 months ago'),
        ('short', 'Asia/Kolkata', '2025-05-31T00:15:00+05:30', '2025-05-01T00:15:00+05:30', '1 MONTH'),
        ('zero', 'UTC', '2025-05-31T23:59:59+00:00', '2025-05-31T23:59:59+00:00', '0 months ago'),
        ('summer', 'America/New_York', '2025-08-15T12:23:34-04:00', '2025-02-15T11:23:34-05:00', 'six months'),
        ('winter', 'America/New_York', '2025-01-15T12:23:34-05:00', '2024-07-15T13:23:34-04:00', '6.months.ago'),
        ('dotted-month', 'UTC', '2025-03-31T09:01:00+00:00', '2025-03-03T12:30:00+00:00', '1.month.ago.12:30'),
        ('dotted-year', 'UTC', '2024-02-29T09:01:00+00:00', '2023-03-01T15:00:00+00:00', 'last.year.AGO 3pm'),
        ('short-clock', 'UTC', '2025-03-31T09:01:00+00:00', '2025-03-03T12:00:00+00:00', 'last month noon'),
        ('leap-month', 'UTC', '2025-03-31T09:01:00+00:00', '2024-03-02T00:00:00+00:00', '13 months midnight'),
        ('leap-year', 'UTC', '2024-02-29T09:01:00+00:00', '2023-03-01T17:00:00+00:00', 'one year ago tea'),
        ('roll-clock', 'Asia/Tokyo', '2025-01-01T00:15:00+09:00', '2024-12-01T23:59:59+09:00',
         '1 month 11:59:59 PM'),
        ('years-clock', 'Asia/Kolkata', '2025-06-15T12:00:00+05:30', '2023-06-15T01:02:03+05:30',
         'two YEARS AGO 1:02:03am'),
        # Months instead carry the starting offset through clock replacement.
        ('summer-clock', 'America/New_York', '2025-08-15T12:23:34-04:00', '2025-02-14T23:30:00-05:00',
         'six months 00:30'),
        ('winter-clock', 'America/New_York', '2025-01-15T12:23:34-05:00', '2024-07-16T00:59:00-04:00',
         'six months ago 23:59'),
        ('gap-replaced', 'America/New_York', '2025-04-09T02:30:00-04:00', '2025-03-09T12:00:00-04:00',
         'one month noon'),
        ('fold-replaced', 'America/New_York', '2025-12-02T01:30:00-05:00', '2025-11-02T12:00:00-05:00',
         'last month 12pm'),
        ('gc', 'UTC', '2025-07-15T15:08:20+00:00', '2025-06-15T15:08:20+00:00', '1.month.ago'),
        ('task', 'UTC', '2025-06-15T15:08:20+00:00', '2023-06-15T15:08:20+00:00', 'two years ago'),
    ):
        cmd = ['prune', '--expire=' + age]
        if case in ('gc', 'pair-gc', 'timed-gc'):
            cmd = [*GC, '--prune=' + age]
        elif case in ('task', 'pair-task', 'timed-task'):
            cmd = ['-c', 'gc.pruneExpire=' + age, *TASK, '--task=gc']
        cut = timestamp(then)
        states = [collect_objects(base / f'{case}-{i}', seed, table, tool, cmd, [cut - 1, cut, cut + 1],
                                  clock=timestamp(now), zone=zone) for i, tool in enumerate((GIT, FORI))]
        check(states[0] == states[1], (case, 'different calendar collection'))
        print('PASS calendar collection', case, flush=True)


def logs(base, seed, table, names, before):
    # Expiry retains equal timestamps. Date deletion removes the first older row.
    for case, age, cmd in (
        ('numeric', 9 * DAY, [*EXPIRE, '--expire=9 days ago']),
        ('clock-today', 3600, [*EXPIRE, '--expire=today 15:08:20']),
        ('clock-future', -1, [*EXPIRE, '--expire=03:08:20 PM']),
        ('clock-yesterday', DAY, [*EXPIRE, '--expire=yesterday 3:08:20pm']),
        ('clock-pattern', DAY, ['-c', 'gc.refs/heads/main.reflogExpire=yesterday 15:08:20', 'reflog', 'expire', '--all']),
        ('clock-task', 1, ['-c', 'gc.reflogExpire=15:08:20', *TASK, '--task=reflog-expire']),
        ('clock-gc', 60, ['-c', 'gc.reflogExpire=3:08:20 pm', *GC, '--no-prune']),
        ('delete-hour', -60, ['reflog', 'delete', '--rewrite', 'main@{15:08:20}']),
        ('delete-yesterday-hour', DAY, ['reflog', 'delete', '--rewrite', 'main@{yesterday 3:08:20PM}']),
        ('clock-week', 7 * DAY, [*EXPIRE, '--expire=last week 3:08:20 pm']),
        ('compound-clock', DAY + 3600, [*EXPIRE, '--expire=one day one hour 15:08:20']),
        ('compound-pattern', 9 * DAY, ['-c', 'gc.refs/heads/main.reflogExpire=last week two days ago 3:08:20pm',
                                       'reflog', 'expire', '--all']),
        ('compound-task', 2 * DAY, ['-c', 'gc.reflogExpire=2.days.3.hours.ago.15:08:20', *TASK,
                                   '--task=reflog-expire']),
        ('delete-compound-clock', DAY, ['reflog', 'delete', '--rewrite', 'main@{1 day 1 hour ago 3:08:20 pm}']),
        ('leading-clock', DAY, [*EXPIRE, '--expire=16:08:20 one day one hour ago']),
        ('leading-gc', 9 * DAY, ['-c', 'gc.reflogExpire=3:08:20 pm last.week.2.days.ago', *GC, '--no-prune']),
        ('leading-task', DAY, ['-c', 'gc.reflogExpire=4:08:20pm 25 hours', *TASK, '--task=reflog-expire']),
        ('delete-leading-clock', DAY, ['reflog', 'delete', '--rewrite', 'main@{16:08:20 1 day 1 hour}']),
        ('timed-month', 32 * DAY + 60, [*EXPIRE, '--expire=one month two days 15:08:20']),
        ('timed-pattern', 62 * DAY + 60, ['-c', 'gc.refs/heads/main.reflogExpire=1 day 2 months ago 3:08:20 PM',
                                          *EXPIRE]),
        ('timed-task', 395 * DAY + 60, ['-c', 'gc.reflogExpire=3:08:20pm one.year.one.month', *TASK,
                                        '--task=reflog-expire']),
        ('timed-gc', 30 * DAY + 60, ['-c', 'gc.reflogExpire=16:08:20 1 month 1 hour', *GC, '--no-prune']),
        ('delete-timed-month', 62 * DAY + 60, ['reflog', 'delete', '--rewrite', 'main@{1.day.2.months.15:08:20}']),
        ('delete-timed-year', 395 * DAY + 60, ['reflog', 'delete', '--rewrite', 'main@{3:08:20 PM 1 year 1 month}']),
        ('pair-month', 32 * DAY, [*EXPIRE, '--expire=one month two days']),
        ('pair-pattern', 62 * DAY, ['-c', 'gc.refs/heads/main.reflogExpire=1 day 2 months ago', *EXPIRE]),
        ('pair-task', 395 * DAY, ['-c', 'gc.reflogExpire=one year one month', *TASK, '--task=reflog-expire']),
        ('pair-gc', 31 * DAY, ['-c', 'gc.reflogExpire=1 month 24 hours', *GC, '--no-prune']),
        ('delete-pair-month', 62 * DAY, ['reflog', 'delete', '--rewrite', 'main@{1 day 2 months ago}']),
        ('delete-pair-year', 395 * DAY, ['reflog', 'delete', '--rewrite', 'main@{one.year.one.month}']),
        ('clock-first-weekday', 14 * DAY, [*EXPIRE, '--expire=3:08:20 pm two Sundays']),
        ('clock-first-month', 30 * DAY, ['-c', 'gc.refs/heads/main.reflogExpire=15:08:20 last.month',
                                         'reflog', 'expire', '--all']),
        ('clock-first-year', 365 * DAY, ['-c', 'gc.reflogExpire=3:08:20PM one year ago', *TASK,
                                        '--task=reflog-expire']),
        ('clock-first-day', DAY, ['-c', 'gc.reflogExpire=15:08:20 yesterday', *GC, '--no-prune']),
        ('delete-clock-first-weekday', 8 * DAY, ['reflog', 'delete', '--rewrite', 'main@{15:08:20 2 Sun ago}']),
        ('delete-clock-first-month', 30 * DAY, ['reflog', 'delete', '--rewrite', 'main@{3:08:20pm 1 month}']),
        ('delete-clock-first-year', 365 * DAY, ['reflog', 'delete', '--rewrite', 'main@{15:08:20 last year}']),
        ('delete-clock-age', 2 * DAY, ['reflog', 'delete', '--rewrite', 'main@{2 days ago 15:08:20}']),
        ('clock-zero', 0, [*EXPIRE, '--expire=0']),
        ('clock-at-zero', 0, [*EXPIRE, '--expire=@00']),
        ('absolute', -DAY, [*EXPIRE, '--expire=' + str(CUT)]),
        ('absolute-header', DAY, [*EXPIRE, '--expire=@' + str(CUT) + ' +0000']),
        ('yesterday', DAY, [*EXPIRE, '--expire=Yesterday']),
        ('word', 10, [*EXPIRE, '--expire=ten seconds ago']),
        ('mixed', 9 * DAY, [*EXPIRE, '--expire=1 WEEK two DAYS ago']),
        ('last', 9 * DAY, [*EXPIRE, '--expire=Last.Week.Two.Days.Ago']),
        ('pattern', 9 * DAY, ['-c', 'gc.refs/heads/main.reflogExpire=nine days', 'reflog', 'expire', '--all']),
        ('task', DAY, ['-c', 'gc.reflogExpire=yesterday', *TASK, '--task=reflog-expire']),
        ('gc', 9 * DAY, ['-c', 'gc.reflogExpire=one week two days ago', *GC, '--no-prune']),
        ('delete-last', 60, ['reflog', 'delete', '--rewrite', 'main@{last minute}']),
        ('delete-mixed', 61, ['reflog', 'delete', '--rewrite', 'main@{one MINUTE 1 second ago}']),
        ('delete-yesterday', DAY, ['reflog', 'delete', '--rewrite', 'main@{yesterday}']),
        # CUT is June 15, 2025. July, August and the following June are 30, 61 and 365 days away.
        ('month', 30 * DAY, [*EXPIRE, '--expire=last month']),
        ('year', 365 * DAY, [*EXPIRE, '--expire=1.YEAR.ago']),
        ('months-pattern', 61 * DAY, ['-c', 'gc.refs/heads/main.reflogExpire=two months', 'reflog', 'expire', '--all']),
        ('year-task', 365 * DAY, ['-c', 'gc.reflogExpire=last year', *TASK, '--task=reflog-expire']),
        ('month-gc', 30 * DAY, ['-c', 'gc.reflogExpire=1.month.ago', *GC, '--no-prune']),
        ('delete-month', 30 * DAY, ['reflog', 'delete', '--rewrite', 'main@{one month ago}']),
        ('delete-year', 365 * DAY, ['reflog', 'delete', '--rewrite', 'main@{last.year}']),
        ('date-iso', DAY, [*EXPIRE, '--expire=2025-06-15']),
        ('date-dash', DAY, [*EXPIRE, '--expire=06-15-2025']),
        ('date-pattern', DAY, ['-c', 'gc.refs/heads/main.reflogExpire=15.06.2025', 'reflog', 'expire', '--all']),
        ('date-task', DAY, ['-c', 'gc.reflogExpire=06/15/2025', *TASK, '--task=reflog-expire']),
        ('delete-date', DAY, ['reflog', 'delete', '--rewrite', 'main@{2025-06-15}']),
        # Delete also has an absolute local timestamp parser; its explicit time wins.
        ('delete-clock', DAY + 3600, ['reflog', 'delete', '--rewrite', 'main@{2025-06-15 15:08:20}']),
        ('weekday', 7 * DAY, [*EXPIRE, '--expire=last Sunday']),
        ('weekday-clock', 7 * DAY + 60, [*EXPIRE, '--expire=last Sunday 15:08:20']),
        ('month-clock', 30 * DAY + 60, ['-c', 'gc.refs/heads/main.reflogExpire=one month ago 3:08:20pm',
                                        'reflog', 'expire', '--all']),
        ('year-clock', 365 * DAY + 60, ['-c', 'gc.reflogExpire=one year 3:08:20PM', *TASK, '--task=reflog-expire']),
        ('weekday-clock-gc', 14 * DAY + 60, ['-c', 'gc.reflogExpire=two Sundays ago 15:08:20', *GC, '--no-prune']),
        ('dotted-calendar', 7 * DAY + 60, [*EXPIRE, '--expire=last.Sun.ago.3:08:20pm']),
        ('delete-dotted-calendar', 30 * DAY + 60, ['reflog', 'delete', '--rewrite', 'main@{1.month.ago.15:08:20}']),
        ('delete-weekday-clock', 8 * DAY + 60, ['reflog', 'delete', '--rewrite', 'main@{2 Sun 15:08:20}']),
        ('delete-month-clock', 30 * DAY + 60, ['reflog', 'delete', '--rewrite', 'main@{last month 15:08:20}']),
        ('delete-year-clock', 365 * DAY + 60, ['reflog', 'delete', '--rewrite', 'main@{one year ago 3:08:20 PM}']),
        ('weekday-gc', 14 * DAY, ['-c', 'gc.reflogExpire=two Sundays ago', *GC, '--no-prune']),
        ('delete-weekday', 8 * DAY, ['reflog', 'delete', '--rewrite', 'main@{2.sun.ago}']),
    ):
        states = []
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{case}-{i}', tool, {}, table, seed=seed)
            r.env['GIT_TEST_DATE_NOW'] = str(CUT + age)
            p = r.run(cmd, exe=tool)
            check(not p.returncode and not p.stdout and not p.stderr, (case, tool.name, p.returncode))
            check(not locks(r) and not (r.dot / 'gc.pid').exists(), 'leaked reservation')
            messages = r.git('reflog show --format=%gs main').splitlines()
            expected = [b'commit: young', b'commit: equal']
            if case.startswith('delete-'):
                expected.append(b'commit (initial): one')
            check(messages == expected, (case, tool.name, 'wrong log boundary', messages))
            state = receipts(r, GIT, names)
            check(state[:2] == before[:2] and state[3] == before[3], 'changed objects or tips')
            verify(r, names, state)
            r.git('fsck --strict --full')
            states.append((state, physical(r, table)))
        check(states[0] == states[1], (case, 'different log images'))
        print('PASS relative log', case, flush=True)


def named_clocks(base, seed, table):
    # At the same reference instant noon and 12:00 select different log rows.
    source = Repo(base / 'source', GIT, {}, table, seed=seed)
    now = timestamp('2025-06-17T11:59:59+00:00')
    boundaries = [('previous', now + 1 - DAY), ('start', now + 1 - DAY // 2), ('next', now + 1)]
    for label, cut in boundaries:
        for offset in (-1, 0, 1):
            source.env['GIT_COMMITTER_DATE'] = f'@{cut + offset} +0000'
            source.commit(f'{label}-{offset}')
    names = source.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(source, GIT, names)
    messages = source.git('reflog show --format=%gs main').splitlines()
    check(len(messages) == 11, 'missing clock boundaries')
    for case, label, limit in (
        ('recent', 'previous', 'noon'),
        ('day', 'start', 'today'),
        ('zero', 'start', 'Midnight'),
        ('numeric', 'next', '12:00'),
        ('explicit', 'next', 'today noon'),
        ('age', 'previous', '1 day ago 12pm'),
        ('compound', 'previous', '1 day 1 hour 12:00'),
        ('compound-named', 'previous', '12.hours.12.hours.ago.noon'),
        ('compound-start', 'start', '1 hour 5 minutes midnight'),
        ('compound-next', 'next', 'one minute last second 12 PM'),
        ('leading-day', 'previous', 'noon one day'),
        ('leading-start', 'start', '12:00 12 hours'),
        ('leading-next', 'next', 'tea 4 hours 60 minutes ago'),
        ('clock-first-yesterday', 'previous', 'noon yesterday'),
        ('clock-first-weekday', 'previous', 'noon last Monday'),
    ):
        index = messages.index(f'commit: {label}-0'.encode())
        for action, cmd in (
            ('expiry', [*EXPIRE, '--expire=' + limit]),
            ('delete', ['reflog', 'delete', '--rewrite', 'main@{' + limit + '}']),
            ('configured', ['-c', 'gc.reflogExpire=' + limit, '-c', 'gc.reflogExpireUnreachable=never',
                            *TASK, '--task=reflog-expire']),
        ):
            expected = messages[:index + 1]
            if action == 'delete':
                expected += messages[index + 2:]
            states = []
            for i, tool in enumerate((GIT, FORI)):
                r = Repo(base / f'{case}-{action}-{i}', tool, {}, table, seed=source)
                r.env['GIT_TEST_DATE_NOW'] = str(now)
                p = r.run(cmd, exe=tool)
                check(not p.returncode and not p.stdout and not p.stderr, (case, action, tool.name, p.returncode))
                check(r.git('reflog show --format=%gs main').splitlines() == expected, (case, action, 'wrong rows'))
                state = receipts(r, GIT, names)
                check(state[:2] == initial[:2] and state[3] == initial[3] and not locks(r), 'changed tips or objects')
                verify(r, names, state)
                r.git('fsck --strict --full')
                states.append((state, physical(r, table)))
            check(states[0] == states[1], (case, action, 'different clock images'))
            print('PASS wall clock log', case, action, flush=True)


def unreachable(base, seed, table):
    # Only the first abandoned commit predates the cutoff. Older reachable entries stay.
    source = Repo(base / 'source', GIT, {}, table, seed=seed)
    for stamp, label in [(CUT - 1, 'old'), (CUT, 'equal'), (CUT + 1, 'young')]:
        source.env['GIT_COMMITTER_DATE'] = f'@{stamp} +0000'
        source.commit(label)
    source.git('reset --hard ' + source.b)
    names = source.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(source, GIT, names)
    expected = source.git('reflog show --format=%gs main').splitlines()
    check(expected.pop(3) == b'commit: old' and len(expected) == 5, 'missing abandoned history')
    for case, age, cmd in (
        ('hour', 0, ['reflog', 'expire', '--expire=never', '--expire-unreachable=15:08:20', 'main']),
        ('age', 1, ['-c', 'gc.reflogExpire=never', '-c', 'gc.reflogExpireUnreachable=1 day 3:08:20pm',
                    *TASK, '--task=reflog-expire']),
        ('date', 1, ['reflog', 'expire', '--expire=never', '--expire-unreachable=2025-06-15', 'main']),
        ('compound', 1, ['reflog', 'expire', '--expire=never', '--expire-unreachable=1 day 1 hour 15:08:20', 'main']),
        ('weekday', 7, ['-c', 'gc.reflogExpire=never', '-c', 'gc.reflogExpireUnreachable=last Sunday',
                        *TASK, '--task=reflog-expire']),
        ('explicit', 30, ['reflog', 'expire', '--expire=never', '--expire-unreachable=last month', 'main']),
        ('month-clock', 30, ['reflog', 'expire', '--expire=never', '--expire-unreachable=last month 15:08:20', 'main']),
        ('weekday-clock', 7, ['-c', 'gc.reflogExpire=never', '-c', 'gc.reflogExpireUnreachable=last Sun 3:08:20pm',
                              *TASK, '--task=reflog-expire']),
        ('configured', 365, ['-c', 'gc.reflogExpire=never', '-c', 'gc.reflogExpireUnreachable=one year ago',
                             *TASK, '--task=reflog-expire']),
    ):
        states = []
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{case}-{i}', tool, {}, table, seed=source)
            r.env['GIT_TEST_DATE_NOW'] = str(CUT + age * DAY)
            p = r.run(cmd, exe=tool)
            check(not p.returncode and not p.stdout and not p.stderr and not locks(r), (case, tool.name, p.returncode))
            check(r.git('reflog show --format=%gs main').splitlines() == expected, 'wrong unreachable calendar cut')
            state = receipts(r, GIT, names)
            check(state[:2] == initial[:2] and state[3] == initial[3], 'changed abandoned objects or tips')
            verify(r, names, state)
            r.git('fsck --strict --full')
            states.append((state, physical(r, table)))
        check(states[0] == states[1], (case, 'different unreachable images'))
        print('PASS calendar unreachable', case, flush=True)


def log_roots(base, seed, table):
    # The only paths to two sibling commits are the two logs. A one-second
    # error in automatic GC planning can discard the sole pack of the survivor.
    source = Repo(base / 'source', GIT, {}, table, seed=seed)
    source.git('config gc.pruneExpire now')
    source.git('config gc.writeCommitGraph false')
    ids = []
    for name, stamp in [('past', CUT - 1), ('equal', CUT)]:
        source.env['GIT_COMMITTER_DATE'] = f'@{stamp} +0000'
        oid = source.git('commit-tree HEAD^{tree} -p HEAD -m ' + name).decode()
        ids.append(oid)
        source.git(['update-ref', '-m', 'save', 'refs/heads/' + name, oid])
        source.git('update-ref -m rewind refs/heads/' + name + ' HEAD')
        check(source.oid(name + '@{1}') == oid, 'missing log-only commit')
    past, equal = ids
    original = source.run(['cat-file', 'commit', equal], exe=GIT)
    check(not original.returncode and original.stdout.endswith(b'\nequal\n'), 'missing original payload')
    refs = source.git('show-ref')
    winter = {case: timestamp(now) for case, _, now in WINTER_CLOCKS}
    for case, limit, cmd in (
        *((case, value, [*TASK, '--task=gc', '--auto']) for case, value, _ in WINTER_CLOCKS),
        ('date', '06-15-2025', GC),
        ('weekday', 'last Sunday', [*TASK, '--task=reflog-expire', '--task=gc']),
        ('hour', '7 days ago 15:08:20', GC),
        ('compound-packed', '6 days 24 hours 3:08:20 pm', [*GC, '--auto']),
        ('leading-packed', '16:08:20 one week one hour', [*TASK, '--task=gc', '--auto']),
        ('clock-first-packed', '3:08:20pm last Sunday', [*GC, '--auto']),
        ('compound-group', 'last week 2 hours ago 15:08:20', [*TASK, '--task=gc', '--task=reflog-expire']),
        ('hour-packed', 'last week 3:08:20 PM', [*TASK, '--task=gc', '--auto']),
        ('date-packed', '2025-06-15', [*TASK, '--task=gc', '--auto']),
        ('weekday-packed', 'last Sun', [*GC, '--auto']),
        ('weekday-clock-packed', 'last Sunday 15:08:20', [*TASK, '--task=gc', '--auto']),
        ('weekday-clock', 'one Sun 3:08:20 pm', [*TASK, '--task=reflog-expire', '--task=gc']),
    ):
        states = []
        for i, tool in enumerate((GIT, FORI)):
            r = Repo(base / f'{case}-{i}', tool, {}, table, seed=source)
            if case in winter:
                r.env.update(TZ='America/New_York', GIT_TEST_DATE_NOW=str(winter[case]))
                check(r.git(['rev-parse', '--since=' + limit]) == f'--max-age={CUT}'.encode(), 'wrong DST fixture')
            else:
                r.env['GIT_TEST_DATE_NOW'] = str(CUT + 7 * DAY)
            indexes = packed(r, past, equal) if '--auto' in cmd else set()
            p = r.run(['-c', 'gc.reflogExpire=never', '-c', 'gc.reflogExpireUnreachable=' + limit, *cmd], exe=tool)
            check(not p.returncode and not p.stdout and not p.stderr, (case, tool.name, p.returncode))
            check(not indexes.intersection(r.packs.glob('*.idx')), 'automatic rollup skipped')
            check(not locks(r) and not (r.dot / 'gc.pid').exists() and r.git('show-ref') == refs, 'changed refs or locks')
            check(not r.git('reflog show past') and r.oid('equal@{1}') == equal, 'wrong log-only survivor')
            check(r.git('reflog show --format=%gs equal').splitlines() == [b'rewind', b'save'], 'changed equal rows')
            for reader in (GIT, FORI):
                check(r.run(['cat-file', '-e', past], exe=reader).returncode == 1, 'retained expired sibling')
                p = r.run(['cat-file', 'commit', equal], exe=reader)
                check(not p.returncode and p.stdout == original.stdout, 'lost sole retained commit')
            states.append(physical(r, table))
            r.git(['update-ref', 'refs/heads/recovered', equal])
            r.git('fsck --strict --full')
        check(states[0] == states[1], (case, 'different log-only images'))
        print('PASS calendar log roots', case, flush=True)


def refusals(base, seed, table, names, initial):
    r = Repo(base, FORI, {}, table, seed=seed)
    (r.dot / 'info/exclude.lock').write_bytes(b'peer')
    oid = r.git('hash-object -w --stdin', data=b'pending relative age\n').decode()

    def image():
        return {p: private_stamp(p) for p in r.dot.rglob('*') if p.is_file()}

    before = image()
    count = 0
    for clock, age in [(str(CUT), value) for value in (
        '24:00', '23:60', '23:59:60', '1:2', '1:02:', '1:02:03:04', '1:02:03.4', '0001:02',
        '0pm', '13 am', 'pm', '12 pm am', 'noonish', 'tea time', 'midnight ago', 'today today',
        'yesterday 24:00', 'yesterday today', 'today 10:00 UTC', 'today 1pm tomorrow', 'yesterday noon 1 day',
        '0 days noon', '0 hours 12:00', '20250615 seconds 12:00', '0001 weeks midnight', '2 days ago 24:00',
        '1 day ago noon ago', '2 days 1pm 2pm', '1 day 1 hour 24:00', '100000 seconds 12:00',
        '1 day 2 hours 03 minutes 15:08:20', '2020 seconds 1 hour 2 minutes 12:00', '1.day.2.hours.3.minutes.noon',
        '1 day 0 hours noon', '0 days 1 hour noon', '1 day 0002 hours noon', '1 day 100000 seconds noon',
        '100000 seconds 1 day noon', '1 day 20250615 seconds 3pm', '1 day ago 1 hour 15:00', '1 day 1 month noon ago',
        'one hour two minutes 15:08:20 UTC', '1 day 2 hours noon ago', '1 day 2 hours 3pm 4pm',
        '12:00 1 day 2 hours 03 minutes', '12:00 1 day 12:00', '12:00 1 month noon', '3 PM two Sundays 1pm',
        'noon 0 months', 'tea 00 years', 'midnight 0 Sundays', 'noon 0002 months', '3pm 20250615 months',
        '3 PM last month ago now', '3pm 1 year 1 day 2pm', 'noon last Sun 2 hours', 'noon Sunday', 'noon 99999 years',
        '12:00 0 hours', '12:00 1 day ago 1 hour', '12:00 100000 seconds', '12:00.1.day.ago',
        '3:08:20 PM 2 hours UTC', '12:00 yesterday noon', 'midnight 1 day noon', 'today 1 day 3 hours',
        'eleven days ago', 'one two days', 'one month two days ago now', 'last day ago two seconds',
        'one week 500000000 seconds', 'last week 0002 days', 'Yesterday 2 days', 'one day 99999999 weeks',
        '0002 months', '99999999 years', '100000000 months', 'one year one month one day', 'last month ago now',
        '56 years ago', '1 month 24 hours ago ago', '1 year ago 2 days',
        '1 month 0 days', '0 years 1 month', '1 month 0001 day', '1 day 0002 months ago',
        '20250101 seconds 1 year', '120000 seconds 1 month', '1 month 100000000 seconds',
        '1 month 99999 weeks', '55 years 12 months', '1 day 56 years', '1 month 2 Mondays',
        '2025-02-29', '02-29-2025', '2025-06-16', '06/16/2025', '16.06.2025', '1969-12-31',
        '2025-06-15 1 day', '2025/06-15', '31.04.2025', '2025-06-15 yesterday',
        '0 Sunday', '0002 Mondays', 'last Tuesday 1 hour', 'two wed ago now', 'last FriDayX',
        '0.months.noon', '1.month.ago.24:00', 'last.Sun.ago.3pm.ago', '0001.year.15:00', '2.Sun.10.30',
        '1.month.ago.15:08:20.1', '1.year.ago.12:00.UTC', '2.days.ago.3pm.4pm', '20250615.days.ago.12:00',
        '0 Sunday noon', '0 months midnight', '00 years 3pm', '0002 Mondays noon', '999999 months 12:00',
        'last FriDayX 11:00', 'one month 23:60', 'last year 24:00', 'last Sunday 00:00 UTC', 'last Sunday noon ago',
        'one year ago 1pm 3pm', '1 month 2 days noon tea', '2 Sun 3 hours tea', 'one month today', 'Sunday midnight',
        '1 month 0 days noon', '12:00 1 year 0002 days', '1 day 1 month 3 PM UTC', '3 PM 1 month 2 days ago noon',
        '1 year 1 month 24:00', '1 year 1 day 1 month noon', '3pm 1 month 1 day 1 hour', '1 month 2 days 12:30.5',
        '12:00 1 month 100000 seconds', '20250101 seconds 1 month 3pm', '1 month 1 day 15:08:20 +0000',
        '99999999 Thursdays', 'Sunday', 'last Sa', 'last mon 2 weeks', '1 Sunday 2 Sundays',
    )] + [('2147483648', 'one second'), ('-1', 'yesterday'), ('10', 'last week'), ('bad', 'two hours')]:
        r.env['GIT_TEST_DATE_NOW'] = clock
        for cmd in (
            ['prune', '--expire=' + age, '--expire=now'],
            [*EXPIRE, '--expire=' + age, '--expire=all'],
            ['reflog', 'delete', 'main@{0}', 'main@{' + age + '}'],
            ['-c', 'gc.reflogExpire=' + age, *TASK, '--task=gc'],
        ):
            p = r.run(cmd, exe=FORI)
            check(p.returncode == 128 and p.stderr and not p.stdout, ('unsafe relative cutoff', cmd, p.returncode))
            check(image() == before, 'mutation before refusal')
            count += 1
    # Unlike a bare clock, a full ISO timestamp still requires an offset outside delete.
    local = '2025-06-15 14:00:00'
    r.env['GIT_TEST_DATE_NOW'] = str(CUT)
    for cmd in (['prune', '--expire=' + local, '--expire=now'], [*EXPIRE, '--expire=' + local, '--expire=all'],
                ['-c', 'gc.reflogExpire=' + local, *TASK, '--task=gc']):
        p = r.run(cmd, exe=FORI)
        check(p.returncode == 128 and p.stderr and not p.stdout and image() == before, 'unsafe local timestamp')
        count += 1
    for zone, now, age in (
        ('America/New_York', '2025-03-09T11:00:00-04:00', '2:30'),
        ('America/New_York', '2025-11-02T11:00:00-05:00', '01:30 AM'),
        ('America/New_York', '2025-03-10T11:00:00-04:00', 'yesterday 02:30'),
        ('America/New_York', '2025-11-03T11:00:00-05:00', 'yesterday 1:30am'),
        ('Australia/Lord_Howe', '2025-04-06T11:00:00+10:30', 'midnight'),
        ('UTC', '1970-01-01T11:59:59+00:00', 'noon'),
        ('UTC', '1970-01-01T11:59:59+00:00', 'yesterday midnight'),
        ('America/New_York', '2025-04-09T02:30:00-04:00', '2025-03-09'),
        ('America/New_York', '2025-12-02T01:30:00-05:00', '11/02/2025'),
        ('Australia/Lord_Howe', '2025-06-15T12:00:00+10:30', '15.12.2024'),
        ('Pacific/Apia', '2012-01-15T12:00:00+14:00', '12-15-2011'),
        ('UTC', '1970-01-02T00:00:00+00:00', 'last Friday'),
        ('UTC', '2038-01-19T03:14:07+00:00', '3552 Sundays'),
        ('America/New_York', '2025-03-10T11:00:00-04:00', 'last Sunday 2:30'),
        ('America/New_York', '2025-03-10T11:00:00-04:00', '1 day 1 hour 2:30'),
        ('America/New_York', '2025-11-03T11:00:00-05:00', '23.hours.60.minutes.ago.1:30am'),
        ('UTC', '1970-01-01T01:01:59+00:00', 'one hour two minutes noon'),
        ('UTC', '1970-01-01T12:00:00+00:00', 'midnight one second'),
        ('UTC', '1970-01-01T12:00:00+00:00', 'noon yesterday'),
        ('UTC', '1970-01-01T12:00:00+00:00', 'noon last Monday'),
        ('UTC', '1970-02-01T09:00:00+00:00', 'noon one month one second'),
        ('UTC', '1970-02-01T00:00:00+00:00', 'one month one second noon'),
        ('America/New_York', '2025-04-09T02:30:00-04:00', 'one month one day noon'),
        ('America/New_York', '2025-04-10T12:00:00-04:00', 'one day one month 2:30am'),
        ('America/New_York', '2025-12-03T12:00:00-05:00', 'one day one month 1:30 AM'),
        ('America/New_York', '2025-11-02T11:00:00-05:00', '1:30am one month one day'),
        ('UTC', '1970-02-01T00:00:00+00:00', 'one month one second'),
        ('UTC', '1970-02-01T00:00:00+00:00', 'one second one month'),
        ('America/New_York', '2025-04-09T02:30:00-04:00', 'one month one day'),
        ('America/New_York', '2025-04-10T02:30:00-04:00', 'one day one month'),
        ('America/New_York', '2025-12-02T01:30:00-05:00', 'one month one year'),
        ('America/New_York', '2025-12-03T01:30:00-05:00', 'one day one month'),
        ('UTC', '1970-02-01T11:59:59+00:00', 'noon last month'),
        ('America/New_York', '2025-03-09T11:00:00-04:00', '2:30 yesterday'),
        ('America/New_York', '2025-03-09T11:00:00-04:00', '2:30 last Sunday'),
        ('America/New_York', '2025-11-02T11:00:00-05:00', '1:30am last year'),
        ('America/New_York', '2025-04-09T12:00:00-04:00', '2:30 last month'),
        ('America/New_York', '2025-12-02T12:00:00-05:00', '1:30am one month'),
        ('America/New_York', '2025-03-09T11:00:00-04:00', '02:30 1 day 1 hour ago'),
        ('America/New_York', '2025-11-02T11:00:00-05:00', '1:30am last week'),
        ('America/New_York', '2025-11-03T11:00:00-05:00', '1 Sun ago 01:30 AM'),
        ('America/New_York', '2025-04-09T12:00:00-04:00', 'one month 2:30'),
        ('America/New_York', '2025-12-02T12:00:00-05:00', 'last month 01:30 AM'),
        ('America/New_York', '2026-03-09T12:00:00-04:00', 'one year ago 2:30am'),
        ('UTC', '1970-01-01T15:00:00+00:00', 'last Wed 23:59:59'),
        ('UTC', '1970-01-31T15:00:00+00:00', 'last month 23:59:59'),
        ('Australia/Lord_Howe', '2025-06-15T12:00:00+10:30', '6 months midnight'),
        ('Pacific/Apia', '2012-01-15T12:00:00+14:00', '1 month tea'),
        ('America/New_York', '2025-04-09T02:30:00-04:00', 'last month'),  # March gap
        ('America/New_York', '2025-12-02T01:30:00-05:00', 'one month'),  # November fold
        ('Australia/Lord_Howe', '2025-06-15T12:00:00+10:30', '6 months'),  # half-hour DST
        ('Pacific/Apia', '2012-01-15T12:00:00+14:00', '1 month'),  # change of date line
    ):
        r.env.update(TZ=zone, GIT_TEST_DATE_NOW=str(timestamp(now)))
        for cmd in (['prune', '--expire=' + age], [*EXPIRE, '--expire=' + age],
                    ['reflog', 'delete', 'main@{0}', 'main@{' + age + '}'],
                    ['-c', 'gc.pruneExpire=' + age, *GC, '--no-prune'],
                    ['-c', 'gc.worktreePruneExpire=' + age, *TASK, '--task=worktree-prune'],
                    ['-c', 'gc.logExpiry=' + age, *GC],
                    ['-c', 'gc.reflogExpireUnreachable=' + age, *TASK, '--task=reflog-expire']):
            p = r.run(cmd, exe=FORI)
            check(p.returncode == 128 and p.stderr and not p.stdout, ('ambiguous calendar', zone, cmd))
            check(image() == before, 'changed a generation before calendar refusal')
            count += 1
    r.env['TZ'] = 'UTC'
    del r.env['GIT_TEST_DATE_NOW']
    verify(r, names, initial)
    r.git(['update-ref', 'refs/pending', oid])
    for reader in (GIT, FORI):
        p = r.run(['cat-file', 'blob', 'refs/pending'], exe=reader)
        check(not p.returncode and p.stdout == b'pending relative age\n', 'lost late object')
    r.git('fsck --strict --full')
    print('PASS relative refusals', count, 'and late publication')


def calendar_operands(base, seed, table):
    # A valid earlier date must not prevent a later option or deletion from running.
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    original = seed.git('reflog show --format=%gs main').splitlines()
    check(len(original) == 2, 'missing sequential deletion control')
    for i, age in enumerate(('3 PM last month', '12:00 1 month', '3 PM two Sundays', '12:00 yesterday',
                             'one month two days', 'one year one month', '1 month 24 hours', '1 day 2 months ago',
                             '1 day 1 month noon', '3pm 1 year 1 day', '1 month 2 days noon')):
        for label, command, expected in (
            ('prune', ['prune', '--expire=' + age, '--expire=now'], original),
            ('expiry', [*EXPIRE, '--expire=' + age, '--expire=all'], []),
            ('delete', ['reflog', 'delete', 'main@{0}', 'main@{' + age + '}'], original[1:]),
            ('gc', ['-c', 'gc.reflogExpire=' + age, *TASK, '--task=gc'], original),
        ):
            states = []
            for j, tool in enumerate((GIT, FORI)):
                r = Repo(base / f'{i}-{label}-{j}', tool, {}, table, seed=seed)
                r.env['GIT_TEST_DATE_NOW'] = str(CUT)
                p = r.run(command, exe=tool)
                check(not p.returncode and not p.stderr and not p.stdout, (age, label, tool.name, p.returncode))
                check(r.git('reflog show --format=%gs main').splitlines() == expected, (age, label, 'wrong rows'))
                state = receipts(r, GIT, names)
                check(state[:2] == initial[:2] and state[3] == initial[3], (age, label, 'changed refs or objects'))
                check(not locks(r) and not (r.dot / 'gc.pid').exists(), (age, label, 'left reservation'))
                verify(r, names, state)
                r.git('fsck --strict --full')
                states.append(state)
            check(states[0] == states[1], (age, label, 'different receipts'))
            print('PASS calendar operand', label, age, flush=True)


def run(base, kind, native):
    table = kind.endswith('reftable')
    seed = Repo(base / 'seed', GIT, {}, table, algorithm=kind.split('-')[0])
    calendar_operands(base / 'operands', seed, table)
    objects(base / 'objects', seed, table)
    calendar(base / 'calendar', seed, table)
    named_clocks(base / 'clocks', seed, table)
    unreachable(base / 'abandoned', seed, table)
    log_roots(base / 'roots', seed, table)
    for stamp, message in [(CUT, 'equal'), (CUT + 1, 'young')]:
        seed.env['GIT_COMMITTER_DATE'] = f'@{stamp} +0000'
        seed.commit(message)
    names = seed.git('cat-file --batch-all-objects --batch-check=%(objectname)') + b'\n'
    initial = receipts(seed, GIT, names)
    logs(base / 'logs', seed, table, names, initial)
    if native:
        refusals(base / 'refusals', seed, table, names, initial)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--kind', required=True, choices=['sha1-files', 'sha256-files', 'sha1-reftable', 'sha256-reftable'])
    parser.add_argument('--native', action='store_true')
    args = parser.parse_args()
    with TemporaryDirectory() as tmp:
        run(Path(tmp).resolve(), args.kind, args.native)
