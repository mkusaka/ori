"""Controls for incomplete and contradictory overlap evidence."""
from pathlib import Path
from subprocess import CompletedProcess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch
import zipfile

from overlap import Repo, compare
from names_pairs import PAIRS
from overlap_results import (CASES, audit, export_branches, export_options, export_shared, folded,
                             helper_archive, helper_exports, helper_imports, helper_push_options, import_exact,
                             import_exact_default, import_exact_guess, import_exact_set, import_guess, import_mixed,
                             helper_options, helper_ref_bytes, import_bare, import_branches, import_default, import_duplex,
                             import_direct_head, import_local_revision, import_namespaces, import_private, import_revision,
                             import_selected, import_tag_checkout, import_tags, import_unknown, import_unresolved_head,
                             interruptions, pairs, paths,
                             push_atomic, push_capabilities, push_dry, push_exit, push_groups, push_includes,
                             push_leases, push_signing, receive_close,
                             recursive_clone, reference_pairs, ssh_push,
                             stopped_branches,
                             storage_controls, storage_schedule, trace_controls)
from path_overlap import replay_stops, retained_peers


def folded_rows(stopped):
    if stopped:
        return ['folded interruption sha1-files directory-to-file SIGKILL PASS original preserved',
                'folded interruption sha256-reftable file-to-directory SIGKILL PASS original preserved',
                'folded interruption sha1-files directory-to-file obstruction PASS original preserved',
                'Stopped checkouts passed in all four formats']
    return ['folded transition sha1-files directory-to-file PASS recovery and retry',
            'folded transition sha256-reftable file-to-directory PASS recovery and retry',
            'files write, close, rename retries passed', 'reftable write, close, rename retries passed']


def import_rows():
    paired = ["known clone b'refs/heads/main' paired", "unknown clone b'refs/heads/main' paired",
              "reverse clone b'refs/heads/main' paired", "fallback clone b'refs/heads/main' paired",
              r"known clone b'refs/heads/topic/\xff' paired", r"unknown list b'refs/heads/topic/\xff' paired",
              "known fetch b'refs/heads/main' paired"]
    def rows(fmt, count):
        guards = ['empty stream refused; unrelated helper scratch ref isolated',
                  'destination mismatch preserved local refs', f'{count} refusals before publication', paired[0]]
        return [fmt + ' ' + row for row in paired + (guards if count else [])]
    return rows('sha1', 0) + rows('sha256', 0) + rows('sha1', 4) + rows('sha256', 8)


def export_rows(new):
    paired = ['fallback () paired', 'plain () paired', 'eof () paired', 'reject () paired',
              "fallback ('--porcelain',) paired"]
    if new:
        paired.append("plain ('--no-thin',) paired")
    native = paired + ['guarded fallback, dry run and push precedence passed',
                       'five failed exports without replay', paired[0]]
    return [fmt + ' ' + row for group in (paired, native) for fmt in ('sha1', 'sha256') for row in group]


def option_rows():
    modes = [('direct', []), ('fallback', ['--no-thin']), ('fallback', ['--no-thin', '--thin']),
             ('unsupported', ['-4']), ('optionless', []), ('wire', ['-6', '--no-thin']),
             ('wire', ['--no-thin', '--thin', '-4'])]
    paired = [f'{mode} {args} paired' for mode, args in modes]
    return [*paired, 'late batch push output and exit failed without replay', *paired,
            'invalid thin replies and trailing dry-run data refused',
            'late list and fetch refused before object publication; clean retry passed']


def byte_rows():
    a, b, c = (b'refs/heads/' + name for name in (b'a"b', 'café'.encode(), b'topic/\xff'))
    rows = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            for mode, cases in [('create', [(a, None), (b, True), (b, False), (c, None), (c, False)]),
                                ('advance', [(c, None), (a, False)])]:
                rows.extend(f'{fmt} {mode} {name} {quote} lease paired' for name, quote in cases)
            rows.extend(f'{fmt} export {name} paired' for name in (c, a, b))
            rows.append(f'{fmt} export-reject {c} paired')
            if native:
                rows.extend([f'{fmt} status boundary passed; oversized names refused before dispatch',
                             f'{fmt} lease refusals and mismatched status without replay passed',
                             f'{fmt} export {c} paired'])
    return rows


def branch_rows():
    rows = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            names = ['main', 'base', 'side']
            for mode, order in [('plain', names), ('reverse', ['base', 'middle', 'main']), ('partial', names),
                                ('fallback', ['side', 'main', 'middle'])]:
                rows.append(f'{fmt} {mode} {order} paired')
            if native:
                rows.extend([f'{fmt} six failed reports without tracking or replay',
                             f'{fmt} six denied batches and preview sent no export', f'{fmt} plain {names} paired'])
    return rows


def selection_rows():
    rows = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            for mode, name, *args in [('plain', b'topic/base'), ('reverse', b'main'), ('plain', b'also'),
                                      ('fallback', b'topic/base', '--no-tags'), ('wide', b'topic/base', '--no-checkout'),
                                      ('unknown', b'topic/base'), ('unknown', b'main'),
                                      ('opaque', b'topic/\xff', '--ref-format=reftable')]:
                rows.append(f'{fmt} {mode} {name} {tuple(args)} paired')
            if native:
                rows.extend([f'{fmt} eleven failed selections without publication or replay',
                             f"{fmt} plain b'topic/base' () paired"])
    return rows


def snapshot_rows(default):
    if default:
        cases = [('plain',), ('last', '--ref-format=reftable'), ('unknown',), ('wide', '--no-checkout'),
                 ('optional',), ('fallback', '--no-tags'), ('tags', '--no-tags'), ('tags', '--no-tags', '-b', 'main')]
        guard = 'ten rejected snapshots without publication or replay'
    else:
        cases = [('full',), ('reverse',), ('fallback', '--no-tags'), ('full', '-b', 'feature/one'),
                 ('early', '--no-tags'), ('full', '--ref-format=reftable')]
        guard = 'invalid, incomplete and selective snapshots refused'
    rows = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            rows.extend(f'{fmt} {case[0]} {case[1:]} paired' for case in cases)
            if not default:
                rows.append(f'{fmt} ordinary bundle paired')
            if native:
                rows.extend([f'{fmt} {guard}', f'{fmt} {cases[0][0]} () paired'])
    return rows


def tag_rows():
    rows = []
    single, no_tags = '--single-branch', '--no-tags'
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            for mode, *args in [('plain', single), ('reverse', single, '--ref-format=reftable'),
                                ('no-peel', single, '-b', 'topic'), ('fallback', single, '-b', 'main'),
                                ('absent', single, '-b', 'topic'), ('plain', no_tags), ('one', no_tags),
                                ('one-unknown', no_tags), ('fallback', no_tags, '--ref-format=reftable')]:
                rows.append(f'{fmt} {mode} {tuple(args)} paired')
            if native:
                rows.extend([f'{fmt} eleven refused tag snapshots without publication or replay',
                             f"{fmt} plain ('--single-branch',) paired"])
    return rows


def bare_rows():
    rows = []
    bare, mirror, single = '--bare', '--mirror', '--single-branch'
    no_tags, tables = '--no-tags', '--ref-format=reftable'
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            for mode, *args in [('heads', bare), ('heads', mirror), ('heads', bare, single, '-b', 'topic'),
                                ('plain', mirror), ('plain', bare), ('plain', bare, no_tags),
                                ('plain', bare, '-b', 'topic'), ('fallback', bare, single),
                                ('plain', bare, single, '-b', 'topic', tables), ('fallback', mirror, tables),
                                ('plain', bare, single, '-b', 'base', no_tags), ('plain', mirror, single, '-b', 'topic')]:
                rows.append(f'{fmt} {mode} {tuple(args)} paired')
            if native:
                for flag in (bare, mirror):
                    rows.append(f'{fmt} {flag} six invalid snapshots refused without publication or replay')
                    rows.append(f'{fmt} plain {(flag,)} paired')
                for flag, backend in ((bare, 'files'), (mirror, 'reftable')):
                    rows.append(f'{fmt} {flag} {backend} peer retained without partial publication')
                    rows.append(f"{fmt} plain {(flag, '--ref-format='+backend)} paired")
    return rows


def selection_log(pairs, controls):
    rows = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            rows.extend(f'{fmt} {line} paired' for line in pairs)
            if native:
                rows.extend(f'{fmt} {line}' for line in controls)
    return rows


def shared_rows():
    return selection_log([
        "plain ['main', 'alias', 'tip']", "partial ['main', 'alias', 'tip']", "reverse ['base', 'main', 'alias']",
        "fallback ['main', 'tip', 'other']", "plain ['base', 'main', 'old']", "partial ['main', 'other', 'alias']",
        'rejected sibling kept previous tracking value', 'middle independent tracking', 'ends independent tracking'],
        ['six invalid reports with full streams but no tracking or replay',
         'five invalid exchanges left previous tracking intact', 'four denied shared batches and preview without export',
         'one repeated source exported to three targets', 'clean shared retry passed'])


def push_option_rows(export=False):
    if export:
        return selection_log(['plain 4', 'fallback 1', 'plain 1', 'plain 1', 'reject 1', 'fallback 4', 'partial 2', 'reverse 1'],
                             ['eleven ineligible exports withheld options and stream',
                              'four option failures before hooks and one hook veto before export',
                              'four failed reports without tracking or replay', 'plain 4 paired'])
    return selection_log(['plain 4', 'fallback 1', 'plain 3', 'plain 1', 'plain 1', 'plain 2', 'plain 1', 'plain 1',
                          'reject 1', 'plain 1'], ['twelve pre-hook refusals and no options on a no-op',
                                                 'hook veto after negotiation prevented both updates', 'fallback 4 paired'])


def exact_rows():
    pairs = """head-plain ('--revision=HEAD',)
head-only ('--revision=HEAD',)
head-fallback ('--revision=HEAD',)
head-mandatory ('--revision=HEAD',)
head-unknown ('--revision=HEAD',)
head-plain ('--revision=HEAD', '--bare')
head-plain ('--revision=HEAD', '--ref-format=reftable')
main-symbolic ('--revision=HEAD',)
base-collision ('--revision=base',)
topic-plain ('--single-branch', '-b', 'topic')
main-plain ('--single-branch', '-b', 'main')
main-plain ('--revision=main',)
main-unknown ('--revision=refs/heads/main',)
main-plain ('--single-branch', '-b', 'main', '--no-tags')
main-fallback ('--single-branch', '-b', 'main', '--bare', '--no-tags')
topic-plain ('--revision=topic',)
topic-unknown ('--revision=refs/heads/topic',)
topic-plain ('--single-branch', '-b', 'topic', '--no-tags')
topic-fallback ('--single-branch', '-b', 'topic', '--bare', '--no-tags')
base-plain ('--revision=base',)
base-unknown ('--revision=refs/tags/base',)
base-plain ('--single-branch', '-b', 'base', '--no-tags')
base-fallback ('--single-branch', '-b', 'base', '--bare', '--no-tags')""".splitlines()
    return selection_log(pairs, [
        'head eight failed imports without publication or replay', pairs[0] + ' paired',
        'main eight failed imports without publication or replay', pairs[11] + ' paired',
        'base eight failed imports without publication or replay', pairs[19] + ' paired',
        'eleven ineligible mappings stopped at capabilities', 'eleven unsupported selections refused before import',
        'files exact private peer retained before checkout', "head-plain ('--revision=HEAD', '--ref-format=files') paired",
        'reftable exact private peer retained before checkout', pairs[6] + ' paired'])


def exact_set_rows():
    pairs = """plain b'refs/heads/main' ('--revision=main',)
two b'HEAD' ('--revision=HEAD',)
symbolic b'refs/heads/main' ('--revision=HEAD',)
reverse b'HEAD' ('--revision=HEAD', '--bare')
mandatory b'refs/heads/alias' ('--revision=refs/heads/alias',)
many b'refs/tags/base' ('--revision=base',)
limit b'refs/heads/main' ('--revision=main',)
fallback b'refs/heads/main' ('--single-branch', '-b', 'main')
plain b'refs/heads/topic' ('--single-branch', '-b', 'topic', '--ref-format=reftable')
reverse b'refs/tags/base' ('--single-branch', '-b', 'base', '--no-tags')
plain b'refs/heads/alias' ('--single-branch', '-b', 'alias', '--bare')
unknown b'HEAD' ('--revision=HEAD',)
unknown b'refs/heads/main' ('--revision=main',)
unknown b'refs/heads/topic' ('--revision=topic',)
unknown b'refs/tags/base' ('--revision=base',)""".splitlines()
    return selection_log(pairs, [
        'twelve invalid mapping sets rejected at capabilities',
        'twelve rejected selections or streams without publication or replay',
        "reverse b'refs/heads/main' ('--revision=main',) paired",
        'files selected private peer retained before checkout',
        "reverse b'refs/heads/main' ('--revision=main', '--ref-format=files') paired",
        'reftable selected private peer retained before checkout',
        "reverse b'refs/heads/main' ('--revision=main', '--ref-format=reftable') paired"])


def exact_default_rows():
    pairs = """plain ()
one ()
unknown ()
reverse ('--no-tags',)
topic ('--ref-format=reftable',)
alias ('--bare',)
fallback ('--bare', '--no-tags')
plain ('--single-branch',)
one ('--single-branch',)
unknown ('--single-branch',)
reverse ('--single-branch', '--no-tags')
topic ('--single-branch', '--ref-format=reftable')
alias ('--single-branch', '--bare')
fallback ('--single-branch', '--bare', '--no-tags')
plain ('--mirror',)
heads ('--no-tags',)
heads ('--single-branch',)
unmapped ('--single-branch',)
unused ('-b', 'topic')
plain ('--single-branch', '--no-tags')""".splitlines()
    return selection_log(pairs, [
        'fifteen incomplete or invalid snapshots refused without publication or replay', 'plain () paired',
        'files [] private peer retained before checkout', "plain ('--ref-format=files',) paired",
        "files ['--single-branch'] private peer retained before checkout",
        "plain ('--single-branch', '--ref-format=files') paired",
        'reftable [] private peer retained before checkout', "plain ('--ref-format=reftable',) paired",
        "reftable ['--single-branch'] private peer retained before checkout",
        "plain ('--single-branch', '--ref-format=reftable') paired"])


def exact_guess_rows():
    common = ["plain main b'refs/heads/main' ()", "plain other b'refs/heads/alias' ('--single-branch',)",
              "reverse other b'refs/heads/main' ('--no-tags',)", "old main b'refs/heads/topic' ('--single-branch', '--bare')",
              "mixed main b'refs/heads/alias' ('--single-branch',)", "unknown other b'refs/heads/alias' ('--ref-format=reftable',)"]
    pairs = [kind + ' ' + line for kind in ('exact', 'branches', 'tags') for line in common]
    pairs.extend(["one plain other b'refs/heads/main' ()", "one plain main b'refs/heads/main' ('--single-branch',)",
                  "exact mixed main b'refs/heads/main' ()", "exact shift main b'refs/heads/alias' ()",
                  "exact unknown main b'refs/heads/main' ('-b', 'topic')", "exact fallback alias b'refs/heads/alias' ('--mirror',)"])
    return selection_log(pairs, [
        'fifteen invalid selections or streams refused without publication or replay',
        'files plain private peer retained',
        "exact plain main b'refs/heads/main' ('--single-branch', '--ref-format=files') paired",
        'files unknown private peer retained', "exact unknown main b'refs/heads/main' ('--ref-format=files',) paired",
        'reftable plain private peer retained',
        "exact plain main b'refs/heads/main' ('--single-branch', '--ref-format=reftable') paired",
        'reftable unknown private peer retained', "exact unknown main b'refs/heads/main' ('--ref-format=reftable',) paired"])


def mixed_rows():
    cases = """plain () paired
reverse ('--mirror',) paired
unused ('--bare',) paired
unknown ('--ref-format=reftable',) paired
required ('--no-tags',) paired
fallback ('--single-branch',) paired
reverse ('--single-branch', '-b', 'topic') paired
plain ('--single-branch', '-b', 'base', '--no-tags') paired
reverse ('--single-branch', '-b', 'release/current', '--bare') paired
plain ('--revision=topic',) paired
unknown ('--revision=base',) paired
direct ('--revision=HEAD',) paired
symbolic ('--revision=HEAD',) paired""".splitlines()
    controls = ['nine failures without publication or replay', 'files private peer retained',
                "plain ('--ref-format=files',) paired", 'reftable private peer retained',
                "plain ('--ref-format=reftable',) paired"]
    rows = [f'{fmt} {group} {case}' for fmt in ('sha1', 'sha256') for group in ('branches', 'tags') for case in cases]
    for fmt in ('sha1', 'sha256'):
        rows.append(f'{fmt} twelve overlapping or invalid sets refused before listing')
        rows.extend(f'{fmt} branches {case}' for case in cases + controls)
        rows.extend(f'{fmt} tags {case}' for case in cases + controls)
    return rows


def guess_rows():
    pairs = """plain main b'refs/heads/main' ()
master other b'refs/heads/master' ()
master main b'refs/heads/main' ()
plain other b'refs/heads/alias' ()
reverse other b'refs/heads/main' ()
reverse alias b'refs/heads/alias' ('--no-tags',)
old main b'refs/heads/topic' ('--no-tags',)
upper main b'refs/heads/main' ('--bare',)
fallback alias b'refs/heads/alias' ('--ref-format=reftable',)
plain main b'refs/heads/main' ('--single-branch',)
master other b'refs/heads/master' ('--single-branch',)
master main b'refs/heads/main' ('--single-branch',)
plain other b'refs/heads/alias' ('--single-branch',)
reverse other b'refs/heads/main' ('--single-branch',)
reverse alias b'refs/heads/alias' ('--single-branch', '--no-tags')
old main b'refs/heads/topic' ('--single-branch', '--no-tags')
upper main b'refs/heads/main' ('--single-branch', '--bare')
fallback alias b'refs/heads/alias' ('--single-branch', '--ref-format=reftable')
mixed main b'refs/heads/alias' ('--single-branch',)
plain main b'refs/heads/main' ('--mirror',)
plain main b'refs/heads/main' ('-b', 'topic')
mixed main b'refs/heads/main' ()
resolve-shift main b'refs/heads/alias' ()
resolve-shift-old main b'refs/heads/main' ()
resolve-shift-old topic b'refs/heads/topic' ()
unknown main b'refs/heads/main' ()
resolve-plain main b'refs/heads/main' ()
resolve-plain other b'refs/heads/alias' ()
resolve-reverse other b'refs/heads/main' ()
resolve-reverse alias b'refs/heads/alias' ('--no-tags',)
resolve-upper main b'refs/heads/main' ('--bare',)
resolve-old main b'refs/heads/topic' ('--ref-format=reftable',)
resolve-old main b'refs/heads/topic' ('--no-tags',)
resolve-master other b'refs/heads/master' ()
resolve-master main b'refs/heads/main' ()
resolve-unknown-master other b'refs/heads/master' ()
resolve-mixed-known main b'refs/heads/main' ()
resolve-other topic b'refs/heads/alias' ()
resolve-fallback alias b'refs/heads/alias' ('--mirror',)
resolve-fallback main b'refs/heads/main' ('-b', 'topic')"""
    controls = """fourteen failed imports without publication or replay
plain main b'refs/heads/main' ('--single-branch',) paired
eleven unresolved imports refused without publication or replay
resolve-plain main b'refs/heads/main' () paired
four failures before ref preparation and witnessed successful retry
files private peer retained before checkout
plain main b'refs/heads/main' ('--ref-format=files',) paired
files deferred private peer retained before checkout
resolve-plain main b'refs/heads/main' ('--ref-format=files',) paired
reftable private peer retained before checkout
plain main b'refs/heads/main' ('--ref-format=reftable',) paired
reftable deferred private peer retained before checkout
resolve-plain main b'refs/heads/main' ('--ref-format=reftable',) paired"""
    return selection_log(pairs.splitlines(), controls.splitlines())


def unknown_rows():
    return selection_log([
        'one ()', 'heads ()', 'plain ()', "mixed ('--bare',)", "reverse ('--mirror', '--ref-format=reftable')",
        "fallback ('--no-tags',)", "heads ('--single-branch', '-b', 'topic')",
        "plain ('--single-branch', '-b', 'base', '--no-tags')", "mixed-tag ('--single-branch', '-b', 'base')",
        'direct ()', 'mixed-direct ()', "plain ('--single-branch',)", "reverse ('--single-branch', '-b', 'base')",
        "mixed-tag ('--single-branch',)", "direct-tags ('--single-branch', '-b', 'topic')"],
        ['nine invalid snapshots refused without publication or replay', 'fallback () paired'])


def revision_rows(local=False):
    if local:
        return selection_log([
            "plain b'main' ()", "plain b'HEAD' ()", "reverse b'heads/main' ('--no-checkout',)", "plain b'also' ()",
            "fallback b'topic/base' ('--no-tags',)", "plain b'refs/heads/topic/base' ('--ref-format=reftable',)",
            "unknown b'topic/base' ()", "unknown b'main' ()", "wide b'also' ()", r"opaque b'topic/\xff' ('--ref-format=reftable',)"],
            ['twelve revision refusals without publication or replay', 'single-source object ID fallback retained',
             'files local branch peer retained before checkout', "plain b'also' ('--ref-format=files',) paired",
             'reftable local branch peer retained before checkout', "plain b'also' ('--ref-format=reftable',) paired"])
    return selection_log([
        'plain main ()', 'plain HEAD ()', "reverse heads/main ('--no-checkout',)", 'fallback topic/base ()',
        "plain refs/heads/topic/base ('--bare',)", "plain topic/base ('--ref-format=reftable',)", 'plain base ()',
        "tags-only refs/tags/base ('--no-tags',)", 'fallback tags/release/current ()', 'shadow base ()',
        'shadow heads/base ()', 'no-head refs/heads/base ()'],
        ['sixteen revision refusals without publication or replay', "plain base ('--ref-format=reftable',) paired",
         'files private peer retained before detached checkout', "plain main ('--ref-format=files',) paired",
         'reftable private peer retained before detached checkout', "plain main ('--ref-format=reftable',) paired"])


def direct_rows():
    return selection_log([
        "plain ['--single-branch', '-b', b'main'] ()", "reverse ['--single-branch', '-b', b'alias'] ('--ref-format=reftable',)",
        "plain ['--single-branch', '-b', b'topic'] ()", "old ['--single-branch', '-b', b'topic'] ()",
        "unlisted ['--single-branch', '-b', b'main'] ()", "unknown-branch ['--single-branch', '-b', b'main'] ()",
        "uppercase ['--single-branch', '-b', b'main'] ()", "symbolic ['--single-branch', '-b', b'alias'] ()",
        "fallback ['--single-branch', '-b', b'base'] ('--no-tags',)", "old ['--single-branch', '-b', b'base'] ()",
        "plain [b'--revision=refs/tags/base'] ()", "plain [b'--revision=refs/heads/main'] ()",
        "local ['--single-branch', '-b', b'alias'] ()", "local [b'--revision=refs/heads/topic'] ()"],
        ['fourteen invalid or implicit selections refused without publication or replay',
         "plain ['--single-branch', '-b', b'main'] ('--ref-format=reftable',) paired"])


def unresolved_rows():
    named = ["plain ['--single-branch', '-b', b'main'] ('--no-tags',)", "plain ['--single-branch', '-b', b'main'] ()",
             "reverse ['--single-branch', '-b', b'topic'] ('--bare',)", "plain ['--single-branch', '-b', b'base'] ('--bare', '--no-tags')",
             "fallback ['--single-branch', '-b', b'topic'] ('--mirror', '--ref-format=reftable')",
             "reverse ['--single-branch', '-b', b'topic'] ('--no-tags',)", "fallback ['--single-branch', '-b', b'base'] ('--no-tags',)",
             "unknown-branch ['--single-branch', '-b', b'main'] ('--no-tags',)", "plain [b'--revision=base'] ()",
             "plain [b'--revision=alias'] ('--ref-format=reftable',)", "local ['--single-branch', '-b', b'topic'] ()",
             "local [b'--revision=main'] ()"]
    pairs = ['unknown ' + row for row in named] + ['dangling ' + row for row in named]
    pairs += ["shadow plain ['--single-branch', '-b', b'base'] ('--no-tags',)", "shadow reverse [b'--revision=base'] ()"]
    return selection_log(pairs, [
        'no implicit tag fallback and eight malformed listings refused before import',
        'unknown fourteen failed snapshots without publication or replay', "unknown plain [b'--revision=topic'] () paired",
        'dangling fourteen failed snapshots without publication or replay', "dangling plain [b'--revision=topic'] () paired",
        'unknown files competing private ref retained before checkout', "unknown plain [b'--revision=main'] ('--ref-format=files',) paired",
        'dangling reftable competing private ref retained before checkout', "dangling plain [b'--revision=main'] ('--ref-format=reftable',) paired"])


def checkout_rows():
    rows = []
    base, current, alias, branch = 'tags/base', 'tags/release/current', 'tags/alias', 'heads/base'
    no_tags, tables = '--no-tags', '--ref-format=reftable'
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            for mode, ref, *flags in [('plain', base), ('plain', base, no_tags), ('fallback', current, tables),
                                      ('plain', current, no_tags), ('plain', alias, tables), ('shadow', branch),
                                      ('shadow', branch, no_tags), ('tags-only', base), ('tags-only', current, no_tags),
                                      ('no-head', branch), ('bare-list', branch, no_tags)]:
                rows.append(f"{fmt} {mode} b'refs/{ref}' {tuple(flags)} paired")
            if native:
                rows.extend([f'{fmt} fifteen invalid selections refused without publication or replay',
                             f"{fmt} fallback b'refs/tags/base' () paired"])
    return rows


def private_rows(tags=False):
    if tags:
        cases = [('plain',), ('reverse', '--ref-format=reftable'), ('heads',), ('fallback', '--no-tags'),
                 ('plain', '-b', 'base'), ('plain', '--no-tags', '-b', 'topic'), ('plain', '--single-branch'),
                 ('fallback', '--single-branch', '-b', 'topic')]
        refused = 'seventeen invalid imports refused without publication or replay'
        peer = 'peer tag retained without partial publication'
    else:
        cases = [('plain',), ('one',), ('flat',), ('reverse', '--ref-format=reftable'),
                 ('fallback', '--no-tags'), ('plain', '-b', 'topic/base'), ('plain', '--single-branch'),
                 ('fallback', '--single-branch', '-b', 'topic/base')]
        refused = '21 failed clones and mapped fetch refused without publication or replay'
        peer = 'private peer retained, no tracking publication'
    rows = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            for mode, *args in cases:
                rows.append(f'{fmt} {mode} {tuple(args)} paired')
            if native:
                rows.append(f'{fmt} {refused}')
                for backend in ('files', 'reftable'):
                    rows.append(f'{fmt} {backend} {peer}')
                    rows.append(f"{fmt} plain ('--ref-format={backend}',) paired")
    return rows


def archive_rows():
    rows = []
    for _ in range(2):
        for label in 'wire legacy both rpc named file zip tgz tar.gz override virtual fallback v1'.split():
            size = 0 if label in ('fallback', 'v1') else 245 if label == 'zip' else 10240
            rows.append(f'{label} paired {size}')
        for route in 'configured no-url explicit reset legacy branch rewrite override'.split():
            rows.append(f'route-{route} paired')
    return rows + ['unprotected, ungranted, denied and reset archive routes refused before contact',
                   'seven failed sessions, draft edit, competing creation, six preflight refusals and clean retry passed']


def duplex_rows():
    rows = []
    for native in (False, True):
        for fmt in ('sha1', 'sha256'):
            for mode, size in [('plain', 4096), ('fallback', 4097), ('early', 65536)]:
                rows.append(f'{fmt} {mode} {size} paired')
            if native:
                rows.append(f'{fmt} five refused batches without publication or replay')
                for size in (4096, 65536):
                    rows.append(f'{fmt} {size} native input EOF and retry passed')
    return rows


def clone_rows():
    modes = 'config config.lock index.lock head ignored index both public veto sibling swap'.split()
    return [f'{backend} {receipt}' for backend in ('files', 'reftable')
            for receipt in ('clean paired', 'fail paired', *(mode + ' checked, retry passed' for mode in modes))]


def transport():
    rows = []
    for scheme in ('http', 'https', 'ssh', 'git'):
        rows.append(f'Transport: {scheme}')
        for op in ('clone', 'fetch', 'push'):
            if op == 'push':
                cuts = 'commands,input-pack,before-status,unpack,report,flush'
            else:
                extra = 'negotiation,' if op == 'fetch' else 'bundle-uri,' if scheme == 'git' else ''
                cuts = f'ls-refs,{extra}section,pack-header,body,trailer,flush'
                if scheme in ('http', 'https'):
                    cuts += ',uri-list,uri-first,uri-second'
            rows.append(f'{scheme} {op} clean refusals: greeting,capabilities,{cuts} control passed')
        rows.append(f'Transport: {scheme} exit 0')
    return rows


def controls():
    rows = '''PASS descriptor limit 256, 1500 refs, update-ref and fetch files
PASS descriptor limit 256, 1500 refs, update-ref and fetch reftable
PASS descriptor limit 256, nested move 1500
PASS skipped move retained peer paths and index, retry succeeded
PASS dirty move preserved edits and path notice without hints
PASS tracking config kept conflicting and independent peer edits
PASS sparse refresh preserved the peer index
PASS archive list retained existing output and symbolic link
PASS nonregular ignore and attribute sources stopped before clean or add
PASS post-save cleanup failure named the saved stash and retained the peer lock
PASS stash publication retained peer slots and hook observations
PASS stash cleanup peer dirty
PASS stash cleanup peer clean
PASS stash cleanup peer scoped
PASS stash cleanup peer missing
PASS stash cleanup peer recreated
PASS stash cleanup peer blocker
PASS stash cleanup peer staged
PASS stash cleanup peer staged-delete
PASS stash cleanup peer extra
PASS stash cleanup peer index
PASS stash cleanup peer same-index
PASS stash cleanup peer head
PASS stash cleanup peer outside
PASS stash cleanup retained post-publication peers and respected path scope
PASS stash reservation close EIO before ('close', 6, '.git/index.lock')
PASS stash reservation close EIO after ('close', 10, '.git/index.lock')
PASS hunk reader accepted regular save and refused symlink and pipe
PASS failed directory tool preserved worktree and named edits
PASS nested move retained in-place gitfile edit
PASS prune preserved concurrent index updates and reserved retirement
PASS submodule registration preserved concurrent pin change
PASS fetched sibling rechecked before publication
'''.splitlines()
    for store in ('files', 'reftable'):
        for event in ('''worktree prune --expire 2.days.ago after-create worktrees/linked/gitdir.lock commit --allow-empty -qm peer live
worktree prune --expire 2.days.ago after-create worktrees/linked/gitdir.lock update-ref refs/worktree/peer HEAD^ live
worktree remove ../linked after-create worktrees/linked/gitdir.lock update-ref HEAD HEAD^ live
worktree add --force --detach ../linked HEAD after-create worktrees/linked/gitdir.lock update-ref HEAD HEAD^ live
worktree move --force ../source ../linked after-create worktrees/linked/gitdir.lock update-ref HEAD HEAD^ live
worktree remove --force ../linked after-create worktrees/linked/gitdir.lock update-ref refs/worktree/peer HEAD^ live
worktree prune --expire 2.days.ago rename retired update-ref HEAD HEAD^ blocked''').splitlines():
            rows.append(f'PASS retirement peer {store} {event}')
        late = 'retained' if store == 'files' else 'blocked'
        rows.append(f'PASS retirement peer {store} worktree prune --expire 2.days.ago rename retired '
                    f'update-ref refs/worktree/peer HEAD^ {late}')
        for event in ('add create', 'add create-file', 'add replace', 'add populate', 'add parent',
                      'move create', 'move create-file', 'move replace', 'move populate', 'move parent',
                      'move lock', 'move source-lock', 'move last-rename'):
            rows.append(f'Verified destination peer {store} {event}')
        rows.append(f'PASS worktree retirement preserved private refs and logs {store}')
        count = 9 if store == 'files' else 6
        for case in 'stage pinned config parent directory unchanged commit attach current'.split()[:count]:
            rows.append(f'PASS fetched checkout peer {store} {case}')
        rows.append(f'PASS fetched submodule preserved peer checkout {store} {count}')
        for phase, cases in [('', 'staged deleted special'), ('init-', 'stage attach config unchanged'),
                             ('connect-', 'stage file extra attach unchanged'),
                             ('checkout-', 'index replace file extra attach config pointer unchanged'),
                             ('fetch-', 'file stage unchanged')]:
            for case in cases.split():
                rows.append(f"PASS retained submodule peer {store == 'reftable'} {phase}{case}")
        for case in 'stage attach config index manifest policy unchanged'.split():
            rows.append(f'PASS local sibling peer {store} {case}')
        rows.append(f'PASS local submodule siblings preserved peer and parent changes {store} 7')
    return rows


def schedules():
    rows = controls()
    for client in ('fori', 'git'):
        for writer in ('mv-batch', 'module-rm-populated', 'module-rm-embedded'):
            for order in ('path first', 'peer first', 'dirty commit first'):
                if order == 'dirty commit first':
                    if writer == 'mv-batch':
                        continue
                    if (client, writer) == ('fori', 'module-rm-embedded'):
                        order = 'external admin move'
                label = repr((client, writer, order))
                rows.extend([f'Planned stops {label} 2', f"{label} 1 ('before', 'index.lock')",
                             f"{label} 2 ('after', 'index.lock')", f'PASS {label}'])
    rows.append('PASS path overlap cleanup')
    return rows


def registry():
    return ['PASS negative: detected missing ref + log with clean fsck',
            *(f'PASS {name}  ' for name in CASES), f'{len(CASES)} pairs, 0 failures, 1.0s']


SIGNING = '''sha1-files check verified both signatures and blocked stale coverage
sha1-files on-demand verified both signatures and blocked stale coverage
sha1-files on-demand verified independent child key, nonce, command and options
sha1-files only verified independent child key, nonce, command and options
sha1-files blocked stale coverage after a signed child update
sha1-files blocked changed child policy
sha1-files blocked changed child provider
sha1-files blocked changed child capability'''.splitlines()


def ssh_rows():
    guards = ['guard 2 [] paired [0, 0]', 'guard 1 [] paired [0, 0]', "guard 0 ['--dry-run'] paired [0, 0]",
              'late 2 [] paired failures child=17 CLI [1, 1]', 'short 2 [] paired [128, 128]', 'real 2 [] paired [0, 0]']
    tail = ['untraced flush and close paired', 'real update paired']
    return [f'{fmt} {row}' for echo in ([], ['custom echo drained']) for fmt in ('sha1', 'sha256')
            for row in guards + echo + tail]


def receiver_rows():
    local = '''guard () {} paired
guard ('--receive-pack=git-receive-pack',) {'version': '1', 'nested': True} paired
guard ('--dry-run',) {'version': '0'} paired
guard () {'configured': True} paired
guard () {'plumbing': True} paired
{} paired failures child=17 CLI [1, 1]
{'plumbing': True} paired failures child=17 CLI [17, 17]
short () {} paired'''.splitlines()
    echoes = ['custom custom echo drained', '../bin/git-receive-pack custom echo drained']
    tail = '''ssh guard ('--receive-pack=git-receive-pack',) {} paired
ssh guard () {'configured': True} paired
ssh guard ('--receive-pack=git-receive-pack',) {'plumbing': True} paired
ssh {} paired failures child=17 CLI [1, 1]
path real update paired
path paired committed failures child=17 CLI [1, 1] retry clean
file real update paired
file paired committed failures child=17 CLI [1, 1] retry clean
ssh real update paired'''.splitlines()
    rows = []
    for cases in (local, local + echoes):
        for fmt in ('sha1', 'sha256'):
            rows.extend(f'{fmt} path {case}' for case in cases)
            rows.extend(f'{fmt} file {case}' for case in cases)
            rows.extend(f'{fmt} {case}' for case in tail)
    return rows


GROUPS = '''sha1-files true blocked conflicting group signing and verified both certificates
sha1-files if-asked blocked conflicting group signing and verified both certificates
sha256-reftable true blocked conflicting group signing and verified both certificates
sha256-reftable if-asked blocked conflicting group signing and verified both certificates'''.splitlines()


def dry_rows():
    rows = []
    for kind in ('sha1-files', 'sha256-reftable'):
        for case in 'normal skip first-veto last-veto child-veto success'.split():
            rows.append(f'{kind} {case} verified recursive dry-run feeds without publication')
        for case in 'repair veto skip signed optional reset'.split():
            rows.append(f'{kind} {case} kept child and later receivers behind the atomic refusal')
    return rows


def atomic_rows():
    rows = []
    for kind in ('sha1-files', 'sha256-reftable'):
        for position in ('original', 'intermediate'):
            for case in 'repair veto delete delivered'.split():
                rows.append(f'{kind} {case} preserved {position} atomic refusal and earlier receipt')
    return rows


def exit_rows():
    rows = []
    for kind in ('sha1-files', 'sha256-reftable'):
        for case in 'create advance same delete'.split():
            rows.append(f'{kind} {case} verified both receipts and preserved competing tracking edit')
        for case in 'single partial batch same push wrong-ref message option control no-name'.split():
            rows.append(f'{kind} {case} kept tracking unchanged after publication')
        cases = ('missing ref unrelated collision reenabled advance delete same lease upstream mapping mixed '
                 'atomic send send-ref send-delete send-mixed')
        for case in cases.split():
            rows.append(f'{kind} {case} validated hook configuration before tracking push')
    return rows


def includes_rows():
    rows = []
    for kind in ('sha1-files', 'sha256-reftable'):
        for case in ('drop', 'delete', 'advance', 'expire', 'reset', 'window', 'ancestor', 'config', 'all',
                     'mixed', 'atomic', 'signer', 'signed-hook', 'no-verify'):
            rows.append(f'{kind} {case} revoked integration evidence prevented publication')
        for case in ('parent', 'child', 'dry', 'only'):
            rows.append(f'{kind} {case} verified recursive publication boundary')
        for case in ('grant', 'delete', 'advance', 'mixed', 'atomic', 'config', 'all', 'no-verify',
                     'pattern', 'literal', 'group', 'hook', 'urls', 'ancestor'):
            rows.append(f'{kind} {case} discovery could not grant integration evidence')
    return rows


def lease_rows():
    first = ['grant', 'delete', 'absent', 'create', 'advance', 'source', 'reflog', 'mixed', 'urls', 'atomic',
             'custom', 'custom-urls']
    sources = ['prune', 'source', 'rename', 'excluded', 'mixed', 'head', 'revision', 'pattern', 'appear',
               'matching', 'current', 'atomic']
    return [f'{kind} {case} kept later lease bound to preflight'
            for kind in ('sha1-files', 'sha256-reftable') for case in first + ['custom-' + s for s in sources]]


def preview_rows():
    changes = 'repair tracking urls parent-urls sibling nested'.split()
    return [f'{group} {change} kept failed preview binding'
            for group in ('sha1-files signed', 'sha1-files option', 'sha256-reftable signed', 'sha256-reftable option')
            for change in changes]


def references():
    rows = []
    for n, (first, second) in enumerate(PAIRS, 1):
        results = [(0, 0), (0, 128), (128, 0), (0, 0)]
        if 'submodule' in (first, second):
            results = [(0, 0)] * 4
        if n in (138, 260):
            results = [(0, 128), (0, 128), (0, 1), (0, 1)]
        rows.append(f'{n} {first} {second} {results}')
    return rows


def stopped():
    return ['linked draft controls sha1 damage 16 replacement 8 obstruction 3',
            'linked draft controls sha256 damage 16 replacement 8 obstruction 3',
            'occupied aliases sha1 files distinct names',
            'occupied aliases sha1 reftable distinct names',
            'occupied aliases sha256 files distinct names',
            'occupied aliases sha256 reftable distinct names',
            'Stopped branch changes passed in all four formats']


def gates():
    lines = []
    for enabled in ('False', 'True'):
        for client in ('git', 'fori'):
            lines.extend(f'PASS {client} {name} IO_ERRORS {enabled}'
                         for name in ('mv-batch', 'module-rm-populated', 'module-rm-embedded'))
        if enabled == 'False':
            lines.extend(['PASS rejected damaged rebase receipts sha1 files 14',
                          'PASS rejected damaged rebase receipts sha256 reftable 14'])
        lines.extend(["PASS git/fori prune commit receipts 13 before+after {'loose': 2}",
                      "PASS fori/git prune commit receipts 13 before+after {'loose': 2}"])
    for writer in ('module-rm-populated', 'module-rm-embedded'):
        lines.extend((f'injected unlink tmp exit 128 {writer} ENOSPC peer preserved, retry 0',
                      f'injected unlink tmp exit 128 {writer} EIO peer preserved, retry 0',
                      f'injected rmdir tmp_objdir exit 128 {writer} ENOSPC peer preserved, retry 0',
                      f'PASS rejected damaged object directory receipts {writer} 5',
                      f'injected rmdir tmp_objdir exit 128 {writer} EIO peer preserved, retry 0'))
    lines.extend([
        'injected unlink one exit 128',
        'injected rename .gitmodules exit 128',
        'PASS draft creation edit 5 link 5 close 10',
        'PASS install collisions clean 2 disputed 8 unlink 6',
        'PASS config drafts: disputed 14 exclusive 2 clean 6',
        'PASS migration drafts sha1 creation 8 close 4 retries 12 clean 2 preview 2',
        'PASS migration drafts sha256 creation 8 close 4 retries 12 clean 2 preview 2',
        'PASS migration switch sha1 retained 9 writer 1',
        'PASS migration switch sha256 retained 9 writer 1',
        'PASS commit drafts sha1 clean 2 peer 10',
        'PASS commit drafts sha256 clean 2 peer 10',
        'Index preimages: full and sparse close 6, exclusive 1, FIFO 4, before rm 2, commit hooks 2, split 2, clean 8',
        'PASS hook indexes regular 4 rejected 6 veto 6',
        'PASS graft retirement sha1-files reservation 1 initial 1 hooks 14 faults 6',
        'PASS graft retirement sha256-reftable reservation 1 initial 1 hooks 14 faults 6',
        'PASS journal reservations merge created 3 moved 2 close 2',
        'PASS journal reservations apply created 3 moved 2 close 2',
        'PASS marker reservations sha1-files quit 6 commit 6 graft 4',
        'PASS marker reservations sha256-reftable quit 6 commit 6 graft 4',
        'PASS compaction boundary sha1 Git early 2 contention 1 late 26 exact [1-3,4] maintenance [1-4]',
        'PASS compaction boundary sha1 native early 2 contention 1 late 23 exact [1-3,4] maintenance [1-4]',
        'PASS compaction boundary sha256 Git early 2 contention 1 late 26 exact [1-3,4] maintenance [1-4]',
        'PASS compaction boundary sha256 native early 2 contention 1 late 23 exact [1-3,4] maintenance [1-4]',
    ])
    return lines


class Evidence(unittest.TestCase):
    def test_folded_skips_are_not_passes_and_partial_runs_are_not_complete(self):
        for stopped in (False, True):
            rows = folded_rows(stopped)
            skip = [row.partition(' PASS ')[0] + ' SKIP distinct names' if ' PASS ' in row else row for row in rows]
            self.assertIn('passed', folded(['unrelated', *rows], stopped=stopped))
            self.assertIn('skipped', folded(skip, stopped=stopped))
            for bad in (skip[:1] + rows[1:], rows[:1] + rows, rows[1::-1] + rows[2:]):
                with self.assertRaises(AssertionError):
                    folded(bad, stopped=stopped)
            for i in range(len(rows)):
                with self.assertRaises(AssertionError):
                    folded(rows[:i] + rows[i+1:], stopped=stopped)

    def test_helper_receipts_are_bound_to_the_source_and_both_clients(self):
        for new in (False, True):
            source = "    pair('plain', '--no-thin')\n" if new else ''
            with patch.object(Path, 'read_text', return_value=source):
                with self.assertRaises(AssertionError):
                    helper_exports(export_rows(not new))
                for review, rows in ((helper_exports, export_rows(new)), (helper_imports, import_rows())):
                    self.assertIn('native pairs', review(rows))
                    for i in range(len(rows)):
                        for replacement in ([], [rows[i], rows[i]], ['paired']):
                            with self.assertRaises(AssertionError):
                                review(rows[:i] + replacement + rows[i+1:])

    def test_linux_helper_controls_are_required_in_order_for_each_client(self):
        for review, rows, counts in ((helper_options, option_rows(), (7, 7)),
                                     (helper_ref_bytes, byte_rows(), (22, 24)),
                                     (export_branches, branch_rows(), (8, 10)),
                                     (import_selected, selection_rows(), (16, 18)),
                                     (import_default, snapshot_rows(True), (16, 18)),
                                     (import_branches, snapshot_rows(False), (14, 16)),
                                     (import_duplex, duplex_rows(), (6, 6)),
                                     (import_tags, tag_rows(), (18, 20)),
                                     (import_private, private_rows(), (16, 20)),
                                     (import_namespaces, private_rows(tags=True), (16, 20)),
                                     (import_tag_checkout, checkout_rows(), (22, 24)),
                                     (import_bare, bare_rows(), (24, 32)),
                                     (import_unknown, unknown_rows(), (30, 32)),
                                     (import_revision, revision_rows(), (24, 30)),
                                     (import_local_revision, revision_rows(local=True), (20, 24)),
                                     (import_direct_head, direct_rows(), (28, 30)),
                                     (import_unresolved_head, unresolved_rows(), (52, 60))):
            self.assertIn(f'{counts[0]} Git and {counts[1]} native pairs', review(rows))
            for i in range(len(rows)):
                for replacement in ([], [rows[i], rows[i]], [rows[(i+1) % len(rows)]]):
                    with self.assertRaises(AssertionError):
                        review(rows[:i] + replacement + rows[i+1:])

    def test_selection_and_export_logs_require_every_control_and_pair(self):
        for review, rows, counts in [(import_guess, guess_rows(), (80, 92)), (export_shared, shared_rows(), (18, 18)),
                                     (import_exact, exact_rows(), (46, 56)), (import_exact_set, exact_set_rows(), (30, 36)),
                                     (import_exact_default, exact_default_rows(), (40, 50)),
                                     (import_mixed, mixed_rows(), (52, 60)),
                                     (import_exact_guess, exact_guess_rows(), (48, 56)),
                                     (helper_push_options, push_option_rows(), (20, 22)),
                                     (export_options, push_option_rows(export=True), (16, 18))]:
            self.assertIn(f'{counts[0]} Git and {counts[1]} native pairs', review(rows))
            for i, row in enumerate(rows):
                for replacement in ([], [row, row], [row.replace('sha', 'other')]):
                    with self.subTest(row=row, i=i), self.assertRaises(AssertionError):
                        review(rows[:i] + replacement + rows[i+1:])

    def test_exact_default_retries_cannot_switch_selection_or_backend(self):
        rows = exact_default_rows()
        for old, new in [('files [] private', "files ['--single-branch'] private"),
                         ('--ref-format=files', '--ref-format=reftable'), ('unmapped', 'heads'),
                         ('fifteen incomplete', 'fourteen incomplete')]:
            with self.subTest(old=old), self.assertRaises(AssertionError):
                import_exact_default([row.replace(old, new) for row in rows])

    def test_direct_head_guess_requires_the_selected_branch_and_matching_peer_retry(self):
        rows = exact_guess_rows()
        for old, new in [('heads/alias', 'heads/main'), ('reverse other', 'reverse main'), ('tags mixed', 'exact mixed'),
                         ('unknown private', 'plain private'), ('fifteen invalid', 'fourteen invalid')]:
            with self.subTest(old=old), self.assertRaises(AssertionError):
                import_exact_guess([row.replace(old, new) for row in rows])
        index = rows.index('sha256 files plain private peer retained')
        rows[index+1], rows[index+3] = rows[index+3], rows[index+1]
        with self.assertRaisesRegex(AssertionError, f'helper line {index+2} of 114'):
            import_exact_guess(rows)

    def test_mixed_mappings_need_refusals_and_peer_retries_in_their_own_group(self):
        rows = mixed_rows()
        for old, new in [('branches files private', 'tags files private'), ('direct', 'symbolic'),
                         ('before listing', 'after listing'), ('tags nine failures', 'branches nine failures'),
                         ('release/current', 'topic')]:
            with self.subTest(old=old), self.assertRaises(AssertionError):
                import_mixed([row.replace(old, new) for row in rows])
        i = rows.index('sha1 branches nine failures without publication or replay')
        moved = rows[:i] + rows[i+5:i+18] + rows[i:i+5] + rows[i+18:]
        self.assertCountEqual(rows, moved)
        with self.assertRaisesRegex(AssertionError, 'expected sha1 branches nine failures'):
            import_mixed(moved)

    def test_helper_diagnostic_identifies_first_missing_line_without_echoing_input(self):
        rows = mixed_rows()
        for changed in [rows[:52], rows[:52] + ['untrusted output'] + rows[53:]]:
            with self.assertRaisesRegex(AssertionError, 'helper line 53 of 126: expected sha1 twelve') as failure:
                import_mixed(changed)
            self.assertNotIn('untrusted', str(failure.exception))
        with self.assertRaisesRegex(AssertionError, 'unexpected helper output after line 126'):
            import_mixed(rows + ['extra'])
        with self.assertRaisesRegex(AssertionError, 'helper line 1 of 100: expected sha1 plain'):
            import_exact_default([])

    def test_implicit_selection_distinguishes_full_and_single_and_deferred_publication(self):
        for old, new in [("mixed main b'refs/heads/alias'", "mixed main b'refs/heads/main'"),
                         ("mixed main b'refs/heads/main'", "mixed main b'refs/heads/alias'"),
                         ('resolve-shift main', 'resolve-shift-old main'), ('deferred private', 'private'),
                         ('witnessed successful retry', 'clean retry')]:
            with self.subTest(old=old), self.assertRaises(AssertionError):
                import_guess([row.replace(old, new) for row in guess_rows()])
        with self.assertRaises(AssertionError):
            helper_push_options(push_option_rows(export=True))
        with self.assertRaises(AssertionError):
            export_options(push_option_rows())

    def test_unresolved_head_keeps_refusals_peers_and_retries_with_their_selection(self):
        rows = unresolved_rows()
        for first, second in [('unknown fourteen', 'dangling fourteen'),
                              ('unknown files competing', 'dangling reftable competing'),
                              ("unknown plain [b'--revision=topic']", "dangling plain [b'--revision=topic']")]:
            changed = rows.copy()
            a, b = [next(i for i, row in enumerate(rows) if row.startswith('sha256 ' + prefix))
                    for prefix in (first, second)]
            changed[a], changed[b] = changed[b], changed[a]
            with self.subTest(first=first), self.assertRaises(AssertionError):
                import_unresolved_head(changed)

    def test_archive_helper_sessions_routes_and_publication_are_independent(self):
        rows = archive_rows()
        self.assertIn('21 Git and 21 native pairs', helper_archive(rows))
        for i, row in enumerate(rows):
            for replacement in ([], [row, row], [rows[i-1]]):
                with self.assertRaises(AssertionError):
                    helper_archive(rows[:i] + replacement + rows[i+1:])
        for label, size in [('wire', 0), ('rpc', 10241), ('named', 1), ('file', 2), ('v1', 1),
                            ('fallback', 3), ('tgz', -1), ('tar.gz', '00'), ('both', '10240 extra')]:
            with self.subTest(label=label), self.assertRaises(AssertionError):
                helper_archive([f'{label} paired {size}' if r.startswith(label + ' ') else r for r in rows])

    def test_recursive_clone_requires_every_retry_in_each_backend(self):
        rows = clone_rows()
        self.assertEqual(recursive_clone(rows), '4 paired clones, 22 destination and hook checks with retries')
        for i, row in enumerate(rows):
            for replacement in ([], [row, row], [rows[i-1]]):
                with self.assertRaisesRegex(AssertionError, 'recursive clone'):
                    recursive_clone(rows[:i] + replacement + rows[i+1:])
        with self.assertRaisesRegex(AssertionError, 'recursive clone'):
            recursive_clone([row for row in rows if row.endswith('paired')])

    def test_publication_controls_are_all_or_none_between_collisions_and_config(self):
        rows = gates()
        i = rows.index('PASS config drafts: disputed 14 exclusive 2 clean 6')
        publication = ['PASS recovery drafts sha1 collision 4 close 8 linked 6',
                       'PASS recovery drafts sha256 collision 4 close 8 linked 6', 'PASS packed draft close 3']
        with self.assertRaisesRegex(AssertionError, 'recovery drafts sha1'):
            trace_controls(rows, require_publication='recovery')
        full = rows[:i] + publication + rows[i:]
        direct = 'PASS direct lock commits clean 4 disputed 16 close 8'
        with self.assertRaisesRegex(AssertionError, 'direct lock commits'):
            trace_controls(full, require_publication='locks')
        for level in (None, 'recovery', 'locks'):
            self.assertIn('25 draft', trace_controls(rows[:i] + publication + [direct] + rows[i:],
                                                     require_publication=level))
            for wrong in ([direct], [direct] + publication, publication + [direct, direct],
                          publication + [direct.replace('16', '15')], publication + [direct.replace('8', '7')]):
                with self.assertRaisesRegex(AssertionError, 'trace receipt'):
                    trace_controls(rows[:i] + wrong + rows[i:], require_publication=level)
        for required in (None, 'recovery'):
            self.assertIn('24 draft', trace_controls(full, require_publication=required))
            for j in range(i, i+3):
                for change in ([], [full[j]]*2, [full[j] + ' extra'], ['PASS clean recovery, Git-self: True']):
                    with self.assertRaisesRegex(AssertionError, 'trace receipt'):
                        trace_controls(full[:j] + change + full[j+1:], require_publication=required)
            for wrong in (publication[::-1], publication[:1]*2 + publication[2:]):
                with self.assertRaisesRegex(AssertionError, 'trace receipt'):
                    trace_controls(rows[:i] + wrong + rows[i:], require_publication=required)

    def test_trace_receipts_are_independent(self):
        rows = gates()
        self.assertEqual(trace_controls(['module-rm-populated baseline git'] + rows + ['verified removal retry']),
                         '12 path traces, 4 linked collectors, 28 damaged rebase controls, 10 damaged directory controls, '
                         '8 removal retries, 2 injected failures, 21 draft, index, graft, journal, marker and compaction controls')
        for i, row in enumerate(rows):
            for replacement in ([], [row, row]):
                with self.subTest(row=row), self.assertRaises(AssertionError):
                    trace_controls(rows[:i] + replacement + rows[i+1:])
        for old, new in [('sha256 reftable', 'sha1 files'), ('14', '13'), ('5', '4'), ('EIO', 'ENOSPC'),
                         ('exit 128', 'exit 0'), ('retry 0', 'retry 128'), ('peer preserved', 'peer lost'),
                         ('IO_ERRORS True', 'IO_ERRORS False'), ('fori/git', 'git/fori'), ("'loose': 2", "'loose': 1"),
                         ('receipts 13', 'receipts 12'), ('unlink one exit 128', 'unlink one exit 1'),
                         ('embedded', 'populated'), ('tmp_objdir', 'tmp'), ('rejected 6 veto 6', 'Git only'),
                         ('reservation 1 initial 1 hooks 14 faults 6', 'Git only'), ('apply created', 'merge created'),
                         ('quit 6 commit 6 graft 4', 'Git only quit 1 commit 1'), ('commit 6 graft 4', 'commit 6 graft 3'),
                         ('link 5 close 10', 'link 5 close 9'), ('FIFO 4', 'FIFO 3'), ('native early', 'Git early'),
                         ('late 23', 'late 26'), ('exact [1-3,4]', 'exact [1-4]'), ('maintenance [1-4]', 'maintenance []')]:
            with self.subTest(old=old), self.assertRaises(AssertionError):
                trace_controls([line.replace(old, new) for line in rows])
        with self.assertRaises(AssertionError):
            trace_controls(rows[:2] + ['PASS Git removal baseline module-rm-populated'] + rows[2:])

    def test_storage_boundaries(self):
        rows = list(storage_schedule())
        self.assertEqual(storage_controls(rows), '12 Git baselines, 108 storage faults and retries')
        self.assertEqual(len(set(rows)), 120)
        self.assertEqual(sum(' Git ' in row for row in rows), 12)
        self.assertEqual(sum(' 128, ' in row for row in rows), 108)
        for number in (5, 9):
            for error in ('EIO', 'ENOSPC', 'EACCES'):
                self.assertIn(f'PASS tag-return unlink {number} .git/objects/pack/tmp {error} 128, receipts intact, retry 0', rows)
        for i, row in enumerate(rows):
            for replacement in ([], [row, row], [rows[i - 1]]):
                with self.subTest(row=row), self.assertRaises(AssertionError):
                    storage_controls(rows[:i] + replacement + rows[i+1:])

    def test_storage_retries_do_not_substitute_for_publication(self):
        rows = list(storage_schedule())
        for old, new in [('import Git object set 3', 'import Git object set 2'),
                         ('publish .promisor', 'publish .rev'), ('adopt .idx', 'publish .idx'),
                         ('tag-return unlink 9', 'tag-return unlink 5'), ('EACCES', 'EIO'),
                         ('ENOSPC 128', 'ENOSPC 0'), ('receipts intact', 'no publication'),
                         ('retry 0', 'retry 128'), ('retry split', 'retry 0'),
                         ('tmp_objdir/tmp', 'pack/tmp'), ('publication intact', 'no publication'),
                         ('import close 12', 'import close 8'), ('checkpoint intact', 'no publication'),
                         ('retry matches Git', 'retry differs'), ('unpack close 5', 'unpack close 4')]:
            with self.subTest(old=old), self.assertRaises(AssertionError):
                storage_controls([line.replace(old, new) for line in rows])
        with self.assertRaisesRegex(AssertionError, 'unexpected storage receipt'):
            storage_controls(rows + [rows[-1]])

    def test_receiver_receipts_require_every_case_and_native_echo_in_order(self):
        for review, rows, count in [(ssh_push, ssh_rows(), 34), (receive_close, receiver_rows(), 108)]:
            self.assertEqual(len(rows), count)
            review(rows)
            for i, row in enumerate(rows):
                for replacement in ([], [row, row], [rows[i-1]]):
                    with self.subTest(row=row, i=i), self.assertRaises(AssertionError):
                        review(rows[:i] + replacement + rows[i+1:])
            control = rows[:16] if review == ssh_push else rows[:50]
            for wrong in (control * 2, rows + ['Traceback'], rows[::-1]):
                with self.assertRaises(AssertionError):
                    review(wrong)

    def test_receiver_child_status_is_not_the_push_or_plumbing_exit(self):
        for review, rows in [(ssh_push, ssh_rows()), (receive_close, receiver_rows())]:
            for i, row in enumerate(rows):
                if 'child=17' not in row:
                    continue
                for bad in ('child=1', 'child=0', 'child=128'):
                    with self.subTest(row=row, bad=bad), self.assertRaises(AssertionError):
                        review(rows[:i] + [row.replace('child=17', bad)] + rows[i+1:])
                for codes in ('[1, 128]', '[0, 0]', '[128, 128]', '[1, 1]', '[17, 17]'):
                    if codes not in row:
                        with self.subTest(row=row, codes=codes), self.assertRaises(AssertionError):
                            old = row.split('CLI ')[1].removesuffix(' retry clean')
                            review(rows[:i] + [row.replace(old, codes)] + rows[i+1:])

    def test_committed_failures_need_the_update_and_retry_for_the_same_receiver(self):
        rows = receiver_rows()
        for i, row in enumerate(rows):
            if 'committed failures' not in row:
                continue
            for wrong in (row.removesuffix(' retry clean'), row.replace('committed ', ''),
                          row.replace('retry clean', 'retry failed'), row.replace(row.split()[1], 'ssh')):
                with self.subTest(wrong=wrong), self.assertRaises(AssertionError):
                    receive_close(rows[:i] + [wrong] + rows[i+1:])
            with self.assertRaises(AssertionError):
                receive_close(rows[:i-1] + [row, rows[i-1]] + rows[i+1:])

    def test_push_signing_requires_independent_child_controls(self):
        push_signing(SIGNING)
        for i, row in enumerate(SIGNING):
            for replacement in ([], [row, row], [row.replace('sha1-files', 'sha256-reftable')], [SIGNING[i-1]]):
                with self.subTest(i=i, replacement=replacement), self.assertRaisesRegex(AssertionError, 'signing'):
                    push_signing(SIGNING[:i] + replacement + SIGNING[i+1:])

    def test_push_schedules_reject_missing_repeated_and_cross_format_receipts(self):
        leases = lease_rows()
        for review, rows, count in ((push_includes, includes_rows(), 64), (push_dry, dry_rows(), 24),
                                    (push_exit, exit_rows(), 62), (push_atomic, atomic_rows(), 16)):
            self.assertEqual(len(rows), count)
            self.assertEqual(len(set(rows)), count)
            review(rows)
            for i, row in enumerate(rows):
                other = rows[(i + count//2) % count]
                for change in ([], [row, row], [other], [leases[i % len(leases)]]):
                    with self.subTest(row=row, change=change), self.assertRaises(AssertionError):
                        review(rows[:i] + change + rows[i+1:])
            with self.assertRaises(AssertionError):
                review(rows + ['Traceback'])

    def test_discovery_cannot_be_replaced_by_revocation_or_recursive_checks(self):
        rows = includes_rows()
        for wrong in (rows[14:18] + rows[:14] + rows[18:], rows[:18] + rows[32:50],
                      rows[:18] + rows[:14] + rows[32:], rows[:14] + rows[18:32] + rows[14:18] + rows[32:]):
            with self.assertRaisesRegex(AssertionError, 'force-if-includes'):
                push_includes(wrong)

    def test_original_atomic_refusals_cannot_substitute_for_intermediate_receivers(self):
        rows = atomic_rows()
        for wrong in (rows[:4] * 2 + rows[8:12] * 2, rows[4:8] + rows[:4] + rows[8:],
                      rows[:4] + rows[8:12], rows[:8] + rows[12:] + rows[8:12]):
            with self.assertRaisesRegex(AssertionError, 'intermediate atomic refusal'):
                push_atomic(wrong)

    def test_receiver_reports_cannot_replace_tracking_hook_preflight(self):
        rows = exit_rows()
        for wrong in (rows[:14] + rows[31:45], rows[:14] + rows[31:], rows[:31] + rows[45:],
                      rows[:14] + rows[45:] + rows[31:45] + rows[14:31]):
            with self.assertRaisesRegex(AssertionError, 'tracking hook'):
                push_exit(wrong)

    def test_live_atomic_skip_and_invalid_same_report_have_distinct_receipts(self):
        for review, rows, i, j in ((push_dry, dry_rows(), 1, 8), (push_exit, exit_rows(), 2, 7)):
            self.assertEqual(rows[i].split()[:2], rows[j].split()[:2])
            rows[i], rows[j] = rows[j], rows[i]
            with self.assertRaises(AssertionError):
                review(rows)

    def test_later_leases_require_every_format_and_both_receiver_schedules(self):
        rows = lease_rows()
        self.assertEqual(len(rows), 48)
        push_leases(rows)
        for i, line in enumerate(rows):
            for replacement in ([], [line, line], [rows[(i + 24) % 48]]):
                with self.subTest(i=i, replacement=replacement), self.assertRaisesRegex(AssertionError, 'lease'):
                    push_leases(rows[:i] + replacement + rows[i+1:])
        for wrong in (rows[12:24] + rows[:12] + rows[24:], rows[:24]*2, rows + ['Traceback']):
            with self.assertRaisesRegex(AssertionError, 'lease'):
                push_leases(wrong)

    def test_group_signing_requires_both_policies_and_certificates_for_each_format(self):
        push_groups(GROUPS)
        for i, row in enumerate(GROUPS):
            for replacement in ([], [row, row], [GROUPS[i-1]], [row.replace('both', 'one')],
                                [row.replace('blocked', 'allowed')], [SIGNING[0]]):
                with self.subTest(i=i, replacement=replacement), self.assertRaisesRegex(AssertionError, 'group signing'):
                    push_groups(GROUPS[:i] + replacement + GROUPS[i+1:])
        for wrong in (GROUPS[::-1], GROUPS[:2] * 2, GROUPS + ['Traceback'], preview_rows()):
            with self.assertRaisesRegex(AssertionError, 'group signing'):
                push_groups(wrong)

    def test_push_previews_require_each_feature_change_and_kind_in_order(self):
        rows = preview_rows()
        self.assertEqual(len(set(rows)), 24)
        push_capabilities(rows)
        for i, row in enumerate(rows):
            for replacement in ([], [row, row], [rows[i-1]], [row.replace('kept', 'lost')], [SIGNING[0]]):
                with self.subTest(i=i, replacement=replacement), self.assertRaisesRegex(AssertionError, 'preview'):
                    push_capabilities(rows[:i] + replacement + rows[i+1:])
        for wrong in (rows[12:] + rows[:12], rows[:12] * 2, rows + ['Traceback'], SIGNING):
            with self.assertRaisesRegex(AssertionError, 'preview'):
                push_capabilities(wrong)
        with self.assertRaisesRegex(AssertionError, 'signing'):
            push_signing(rows)

    def test_reference_schedule(self):
        rows = references()
        self.assertEqual(reference_pairs(rows), '340 reference pairs, 1360 orders')
        for bad in ([], rows[:-1], rows[180:], rows + rows[:1], rows[1::-1] + rows[2:],
                    [rows[1]] + rows[1:], [rows[0].replace('status add', 'add status')] + rows[1:]):
            with self.assertRaises(AssertionError):
                reference_pairs(bad)

    def test_reference_traceback_does_not_inflate_completed_count(self):
        rows = references()[:221]
        rows.append('Traceback (most recent call last):')
        rows.extend(['not a result'] * 117)
        rows.append('AssertionError: superproject changed')
        self.assertEqual(len(rows), 340)
        with self.assertRaisesRegex(AssertionError, '221/340 complete; .*222 checkout submodule.*superproject'):
            reference_pairs(rows)
        with self.assertRaisesRegex(AssertionError, '221/340 complete; .*222 checkout submodule'):
            reference_pairs(rows[:221])
        rows[4] = '5 unexpected pair'
        with self.assertRaisesRegex(AssertionError, '4/340 complete; .*reference pair 5 '):
            reference_pairs(rows)

    def test_four_complete_reference_results(self):
        rows = references()
        for old, new in [('(0, 0)', '(1, 1)'), ('(128, 0)', '(128, 1)'), ('(0, 128)', '(0, -9)'),
                         ('(0, 128)', '(0, 129)'), ('(0, 128), ', ''), (']', ', (0, 0)]'), (']', '] error')]:
            with self.subTest(new=new), self.assertRaisesRegex(AssertionError, 'reference pair 1 '):
                reference_pairs([rows[0].replace(old, new)] + rows[1:])

    def test_unrelated_peers_cannot_mask_set_url_refusals(self):
        rows = references()
        for n in (222, 252, 256, 272, 285, 288, 301, 304, 306, 307, 330):
            first, second = PAIRS[n-1]
            for order in range(4):
                for refusal in ((128, 0), (0, 128), (0, 1)):
                    results = [(0, 0)] * 4
                    results[order] = refusal
                    bad = rows.copy()
                    bad[n-1] = f'{n} {first} {second} {results}'
                    with self.assertRaisesRegex(AssertionError, f'wrong set-url receipt for reference pair {n}'):
                        reference_pairs(bad)

    def test_paused_rebase_requires_failed_peer(self):
        for n, peer in ((138, 'pull'), (260, 'merge')):
            self.assertEqual(PAIRS[n-1], (peer, 'rebase'))
            for wrong in ('(128, 0)', '(0, 128)', '(0, 0)'):
                rows = references()
                rows[n-1] = rows[n-1].removesuffix('(0, 1)]') + wrong + ']'
                with self.assertRaisesRegex(AssertionError, f'wrong rebase receipt for reference pair {n}'):
                    reference_pairs(rows)

    def test_stopped_traceback_reports_only_bounded_source_frames(self):
        trace = ['Traceback (most recent call last):',
                 '  File "private/names_stopped.py", line 4, in <module>',
                 '  File "private/names_stopped.py", line 12, in branch_races',
                 '  File "private/linked_drafts.py", line 73, in inspect',
                 '  File "private/linked_drafts.py", line 19, in check',
                 '  File "private/other.py", line 50, in unrelated',
                 'AssertionError: ' + 'private' * 500]
        for prefix in ([], stopped()[:2], stopped()):
            with self.assertRaises(AssertionError) as caught:
                stopped_branches(prefix + trace)
            self.assertEqual(str(caught.exception), 'stopped branch traceback: names_stopped.py:12 branch_races'
                             ' -> linked_drafts.py:73 inspect -> linked_drafts.py:19 check')
        with self.assertRaisesRegex(AssertionError, 'unknown location'):
            stopped_branches(trace[:1] + trace[-2:])

    def test_failed_branch_job_distinguishes_a_later_failure_from_missing_replacement(self):
        marker = 'table replacement: early refusal, manifest guard, second-link EIO with peer and clean rollback'
        linked = stopped()[:2]
        trace = ['Traceback (most recent call last):',
                 '  File "private/names_stopped.py", line 18, in branch_races', 'AssertionError: private']
        for rows, state in ((linked + [marker] + trace, 'present'),
                            (linked + [marker] + stopped()[2:] + trace, 'present'),
                            (linked + trace, 'missing or invalid'),
                            (linked + trace + [marker], 'missing or invalid'),
                            (linked[::-1] + [marker] + trace, 'missing or invalid'),
                            (linked + [marker, marker] + trace, 'missing or invalid')):
            with self.assertRaises(AssertionError) as caught:
                stopped_branches(rows, require_replacement=True)
            self.assertEqual(str(caught.exception), 'stopped branch traceback: names_stopped.py:18 branch_races '
                             f'(table replacement receipt: {state})')

    def test_table_replacement_requires_one_complete_third_receipt(self):
        marker = 'table replacement: early refusal, manifest guard, second-link EIO with peer and clean rollback'
        for folded in (False, True):
            old = stopped()
            if folded:
                old = [line.replace('files distinct names', 'files folding protected') for line in old]
            self.assertNotIn(marker, stopped_branches(old, require_folded=folded))
            with self.assertRaisesRegex(AssertionError, 'missing table replacement'):
                stopped_branches(old, require_folded=folded, require_replacement=True)
            rows = old[:2] + [marker] + old[2:]
            for strict in (False, True):
                self.assertIn(marker, stopped_branches(rows, require_folded=folded, require_replacement=strict))
                for i in range(len(rows)):
                    if i != 2:
                        with self.assertRaises(AssertionError):
                            stopped_branches(old[:i] + [marker] + old[i:], require_replacement=strict)
                for invalid in ([marker, marker], [marker.replace('EIO', 'ENOSPC')],
                                [marker.removesuffix(' and clean rollback')], [marker.replace('with peer', '')]):
                    with self.assertRaises(AssertionError):
                        stopped_branches(old[:2] + invalid + old[2:], require_replacement=strict)
            if not folded:
                with self.assertRaisesRegex(AssertionError, 'did not exercise folded aliases'):
                    stopped_branches(rows, require_folded=True, require_replacement=True)

    def test_stopped_branch_controls(self):
        rows = stopped()
        self.assertIn('sha1 files distinct names', stopped_branches(rows))
        folded = [line.replace('files distinct names', 'files folding protected') for line in rows]
        for algorithm in ('sha1', 'sha256'):
            self.assertIn(f'{algorithm} files folding protected', stopped_branches(folded))
        for i in range(2, 6):
            for replacement in ([], [rows[i]] * 2, [rows[i - 1]], [rows[i] + ' extra'],
                                [rows[i].replace('distinct names', 'folding protected' if i % 2 else 'folding')]):
                with self.assertRaises(AssertionError):
                    stopped_branches(rows[:i] + replacement + rows[i + 1:])
        for bad in ([], rows[1:], rows[:-1], [rows[1], *rows[1:]], rows[:2][::-1] + rows[2:],
                    rows + ['cleanup failed'], rows + rows[-1:]):
            with self.assertRaises(AssertionError):
                stopped_branches(bad)
        for text in ('damage 16', 'replacement 8', 'obstruction 3'):
            with self.assertRaises(AssertionError):
                stopped_branches([rows[0].replace(text, 'Git baselines 2'), *rows[1:]])

    def test_destination_peers_before_retirement(self):
        rows = schedules()
        positions = [i for i, line in enumerate(rows) if line.startswith('Verified destination peer')]
        self.assertEqual(len(positions), 26)
        for i in positions:
            for replacement in ([], [rows[i]] * 2, [rows[i-1]]):
                with self.subTest(receipt=rows[i]), self.assertRaises(AssertionError):
                    paths(rows[:i] + replacement + rows[i+1:])
        for old, new in [('files move lock', 'files move source-lock'), ('files add create', 'reftable add create'),
                         ('reftable move last-rename', 'reftable add last-rename')]:
            with self.assertRaises(AssertionError):
                paths([line.replace(old, new) for line in rows])

    def test_trace_requires_both_apple_arm_slices(self):
        from overlap import TRACE, build_trace

        def compile_trace(args, check):
            self.assertTrue(check)
            self.assertEqual([args[i+1] for i, arg in enumerate(args) if arg == '-arch'], ['arm64', 'arm64e'])
            source, = (Path(arg) for arg in args if str(arg).endswith('.c'))
            self.assertEqual(source.read_bytes(), TRACE.encode())

        with TemporaryDirectory() as tmp, patch('overlap.sys.platform', 'darwin'), patch('overlap.os.uname') as host, \
                patch('overlap.sp.run', side_effect=compile_trace), patch('overlap.sp.check_output') as arches:
            host.return_value.machine = 'arm64'
            arches.return_value = b'arm64\n'
            with self.assertRaisesRegex(RuntimeError, 'missing trace architecture'):
                build_trace(Path(tmp), io_errors=True)
            arches.return_value = b'arm64 arm64e\n'
            self.assertIn('DYLD_INSERT_LIBRARIES', build_trace(Path(tmp), io_errors=True))
            self.assertFalse(list(Path(tmp).glob('*.c')))

    def test_observer(self):
        repo = Repo.__new__(Repo)
        for status, output, valid in [(0, b'refs/heads/main\n', True), (1, b'', True),
                                      (-9, b'', False), (128, b'', False), (0, b'', False), (1, b'x', False)]:
            def run(cmd, cwd=None):
                if cmd == 'symbolic-ref -q HEAD':
                    return CompletedProcess(cmd, status, output, b'')
                return CompletedProcess(cmd, 0, b'', b'')
            repo.run = run
            repo.errors = []
            self.assertEqual(repo.snapshot()['sym'], output)
            self.assertEqual(not repo.errors, valid, status)

    def test_missing_receipt(self):
        self.assertEqual(compare({'peer': None}, {}), ['peer'])
        self.assertEqual(compare({}, {'peer': None}), ['peer'])
        self.assertEqual(compare({'peer': None}, {'peer': None}), [])

    def test_registry(self):
        rows = registry()
        pairs(rows)
        for bad in (rows[1:], rows[:-1], [*rows[:2], *rows[1:2], *rows[3:]],
                    [*rows[:-1], rows[-1].replace('0 failures', '1 failures')]):
            with self.assertRaises(AssertionError):
                pairs(bad)

    def test_path_coverage(self):
        rows = schedules()
        self.assertEqual(paths(rows), '16 path schedules, 32 checkpoints')
        for i, row in enumerate(rows):
            with self.subTest(missing=row), self.assertRaises(AssertionError):
                paths(rows[:i] + rows[i+1:])
            with self.subTest(duplicate=row), self.assertRaises(AssertionError):
                paths(rows[:i] + rows[i:i+1] + rows[i:])

    @patch('path_overlap.Repo')
    @patch('path_overlap.retained_peer')
    @patch('path_overlap.retained_pool_peer')
    def test_retained_submodule_receipts_follow_both_live_schedules(self, pool, peer, repo):
        repo.return_value.git.return_value = b'tip'
        for table in (False, True):
            retained_peers(Path('unused'), {}, table)
        self.assertEqual(len({(c.args[2], *c.args[4:]) for c in pool.call_args_list}), 62)
        actual = [f'PASS retained submodule peer {call.args[2]} {call.args[4]}' for call in peer.call_args_list]
        self.assertEqual(len(set(actual)), 46)
        self.assertEqual([line for line in controls() if line.startswith('PASS retained submodule peer')], actual)
        rows = schedules()
        first = rows.index(actual[0])
        for wrong in (actual[1], actual[23], actual[0].replace('False', 'files')):
            with self.assertRaisesRegex(AssertionError, 'retained submodule peer'):
                paths(rows[:first] + [wrong] + rows[first+1:])

    @patch('path_overlap.print')
    def test_live_stop_requires_the_rename_destination(self, output):
        label = ('fori', 'mv-batch', 'path first')
        baseline = [('before', 'tmp_fori_123_0'), ('rename-after', 'two')]
        for actual in [('rename-before', 'two'), ('rename-after', 'three'), ('rename-after', 'two')]:
            def run(n):
                if n is None:
                    return baseline
                return ('before', 'tmp_fori_456_0') if n == 1 else actual

            output.reset_mock()
            if actual == baseline[-1]:
                replay_stops(label, run)
                output.assert_called_with('PASS', label, flush=True)
            else:
                with self.assertRaisesRegex(AssertionError, 'different stop'):
                    replay_stops(label, run)
                output.assert_called_with(label, 2, baseline[-1], flush=True)
            output.assert_any_call('Planned stops', label, 2, flush=True)

    def test_path_baseline_is_independent_of_pass(self):
        rows = schedules()
        first = len(controls())
        for i, old, new in [(0, ' 2', ' 0'), (0, ' 2', ' 3'), (0, 'fori', 'git'), (1, ' 1 ', ' 2 '),
                            (2, 'after', 'not-a-gate'), (2, 'index.lock', ''), (3, 'path first', 'peer first')]:
            bad = rows.copy()
            bad[first+i] = bad[first+i].replace(old, new)
            with self.subTest(new=new), self.assertRaises(AssertionError):
                paths(bad)
        # A shorter valid baseline is not the same as a lost final checkpoint.
        rows[first] = rows[first].removesuffix(' 2') + ' 1'
        del rows[first+2]
        self.assertEqual(paths(rows), '16 path schedules, 31 checkpoints')

    def test_rule_sources_precede_stash_cleanup(self):
        rows = schedules()
        i = rows.index('PASS nonregular ignore and attribute sources stopped before clean or add')
        pair = rows[i:i+2]
        for replacement in (pair[1:], [rows[i]] + pair, pair[::-1]):
            with self.assertRaises(AssertionError):
                paths(rows[:i] + replacement + rows[i+2:])

    def test_stash_slot_receipt(self):
        rows = schedules()
        i = rows.index('PASS stash publication retained peer slots and hook observations')
        for replacement in ([], [rows[i]] * 2, [rows[i - 1]]):
            with self.assertRaises(AssertionError):
                paths(rows[:i] + replacement + rows[i + 1:])

    def test_stash_reservations(self):
        rows = schedules()
        for old, new in [('after (', 'before ('), ('10,', '6,'), ('10,', '5,'), ('6,', '0,'),
                         ('EIO', 'ENOSPC'), ("'close'", "'unlink'"), ('.git/index.lock', '.git/index'),
                         ('peer staged-delete', 'peer staged'), ('peer outside', 'peer dirty')]:
            with self.subTest(new=new), self.assertRaises(AssertionError):
                paths([row.replace(old, new) for row in rows])
        paths([row.replace('10,', '11,').replace('6, ', '7, ') if 'reservation' in row else row for row in rows])

    def test_peer_outcomes_are_not_interchangeable(self):
        rows = schedules()
        for old, new in [('HEAD^ retained', 'HEAD^ blocked'), ('HEAD^ blocked', 'HEAD^ live'),
                         ('rename retired', 'after-create worktrees/linked/gitdir.lock'),
                         ('files attach', 'files current'), ('reftable manifest', 'reftable policy')]:
            bad = [line.replace(old, new) for line in rows]
            self.assertNotEqual(bad, rows)
            with self.assertRaises(AssertionError):
                paths(bad)

    def test_path_diagnostics_and_cleanup(self):
        rows = schedules()
        paths(rows[:40] + ['module-rm-populated baseline fori :sub ...'] + rows[40:])
        for bad in (rows + ['late error'], ['FAIL lost peer'] + rows, ['Traceback (most recent call last):'] + rows,
                    [s.replace('256, nested move 1500', '32, nested move 24') for s in rows],
                    [s.replace('checkout reftable 6', 'checkout reftable 5') for s in rows]):
            with self.assertRaises(AssertionError):
                paths(bad)

    def test_transport(self):
        rows = transport()
        self.assertEqual(interruptions(rows), '12 transport groups, 113 interruptions')
        for missing in range(len(rows)):
            with self.assertRaises(AssertionError):
                interruptions(rows[:missing] + rows[missing+1:])
        for drop in ('before-status,', 'unpack,', 'uri-second', 'negotiation,', 'bundle-uri,', 'exit 0'):
            with self.assertRaises(AssertionError):
                interruptions([row.replace(drop, '') for row in rows])

    @patch('overlap_results.print')
    def test_archive(self, _print):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            data = {'overlap.txt': registry(), 'path-overlap.txt': schedules(), 'interrupt.txt': transport(),
                    'names-pairs.txt': references(), 'names-stopped.txt': stopped(), 'trace-gates.txt': gates(),
                    'storage-closes.txt': list(storage_schedule()), 'clone-recursive.txt': clone_rows(),
                    'switch-stopped.txt': folded_rows(True), 'checkout-publication.txt': folded_rows(False),
                    'import-format.txt': import_rows(), 'helper-export.txt': export_rows(False),
                    'helper-options.txt': option_rows(), 'helper-ref-bytes.txt': byte_rows(),
                    'export-branches.txt': branch_rows(), 'import-selected.txt': selection_rows(),
                    'import-default.txt': snapshot_rows(True), 'import-branches.txt': snapshot_rows(False),
                    'import-duplex.txt': duplex_rows(), 'import-tags.txt': tag_rows(),
                    'import-private.txt': private_rows(), 'import-namespaces.txt': private_rows(tags=True),
                    'helper-archive.txt': archive_rows(), 'import-tag-checkout.txt': checkout_rows(),
                    'import-bare.txt': bare_rows(), 'push-signing.txt': SIGNING, 'push-capabilities.txt': preview_rows(),
                    'ssh-push.txt': ssh_rows(), 'receive-close.txt': receiver_rows(), 'push-groups.txt': GROUPS,
                    'push-leases.txt': lease_rows(), 'push-includes.txt': includes_rows(),
                    'push-dry.txt': dry_rows(), 'push-exit.txt': exit_rows(), 'push-atomic.txt': atomic_rows(),
                    'import-unknown.txt': unknown_rows(), 'import-revision.txt': revision_rows(),
                    'import-local-revision.txt': revision_rows(local=True), 'import-direct-head.txt': direct_rows(),
                    'import-unresolved-head.txt': unresolved_rows(), 'import-guess.txt': guess_rows(),
                    'import-exact.txt': exact_rows(), 'import-exact-set.txt': exact_set_rows(),
                    'import-exact-default.txt': exact_default_rows(), 'import-mixed.txt': mixed_rows(),
                    'import-exact-guess.txt': exact_guess_rows(),
                    'export-shared.txt': shared_rows(), 'helper-push-options.txt': push_option_rows(),
                    'export-options.txt': push_option_rows(export=True)}
            with zipfile.ZipFile(root/'results.zip', 'w') as archive:
                for name, rows in data.items():
                    (root/name).write_text('\n'.join(rows))
                    archive.write(root/name, name)
            with patch.object(Path, 'read_text', return_value=''):
                audit(root)
                audit(root/'results.zip')
                for os_name in ('Linux', 'macOS'):
                    with self.assertRaisesRegex(AssertionError, 'trace-gates.txt: .*recovery drafts sha1'):
                        audit(root/'results.zip', os_name, require_publication='recovery')
                with zipfile.ZipFile(root/'incomplete.zip', 'w') as archive:
                    for name, rows in data.items():
                        if name == 'push-includes.txt':
                            rows = rows[:32] * 2
                        if name == 'push-dry.txt':
                            rows = rows[:6] + rows[12:]
                        if name == 'push-exit.txt':
                            rows = rows[:-1]
                        if name == 'push-atomic.txt':
                            rows = rows[:4] * 2 + rows[8:]
                        if name == 'import-exact-default.txt':
                            rows = rows[:40] + rows[41:]
                        if name == 'import-mixed.txt':
                            rows = rows[:52] + ['unexpected output'] + rows[53:]
                        archive.writestr(name, '\n'.join(rows))
                with self.assertRaises(AssertionError) as failure:
                    audit(root/'incomplete.zip')
                self.assertIn('push-includes.txt: missing or unexpected force-if-includes', str(failure.exception))
                self.assertIn('push-dry.txt: missing or unexpected recursive push', str(failure.exception))
                self.assertIn('push-exit.txt: missing or unexpected receiver exit', str(failure.exception))
                self.assertIn('push-atomic.txt: missing or unexpected final or intermediate', str(failure.exception))
                self.assertIn('import-exact-default.txt: helper line 41 of 100', str(failure.exception))
                self.assertIn('import-mixed.txt: helper line 53 of 126', str(failure.exception))
                self.assertNotIn('unexpected output', str(failure.exception))
            for name in ('import-format.txt', 'helper-export.txt', 'helper-options.txt', 'helper-ref-bytes.txt',
                         'export-branches.txt', 'import-selected.txt', 'import-default.txt', 'import-branches.txt',
                         'import-duplex.txt', 'import-tags.txt', 'import-private.txt', 'import-namespaces.txt',
                         'import-tag-checkout.txt', 'import-bare.txt', 'push-signing.txt', 'push-capabilities.txt',
                         'ssh-push.txt', 'receive-close.txt', 'push-groups.txt', 'push-leases.txt', 'push-includes.txt',
                         'push-dry.txt', 'push-exit.txt', 'push-atomic.txt',
                         'import-unknown.txt', 'import-revision.txt', 'import-local-revision.txt', 'import-direct-head.txt',
                         'import-unresolved-head.txt', 'import-guess.txt', 'import-exact.txt', 'import-exact-set.txt',
                         'import-exact-default.txt', 'import-mixed.txt', 'import-exact-guess.txt', 'export-shared.txt',
                         'helper-push-options.txt', 'export-options.txt'):
                (root/name).unlink()
                with self.assertRaisesRegex(AssertionError, name + ':'):
                    audit(root)
            audit(root, 'macOS')
            with self.assertRaisesRegex(AssertionError, 'sha1 files did not exercise folded aliases'):
                audit(root, 'macOS', require_folded=True)
            aliases = root/'names-stopped.txt'
            original = aliases.read_text()
            protected = original.replace('files distinct names', 'files folding protected')
            aliases.write_text(protected.replace('sha256 files folding protected', 'sha256 files distinct names'))
            with self.assertRaisesRegex(AssertionError, 'sha256 files did not exercise folded aliases'):
                audit(root, 'macOS', require_folded=True)
            aliases.write_text(protected)
            audit(root, 'macOS', require_folded=True)
            with zipfile.ZipFile(root/'folded.zip', 'w') as archive:
                for name in data:
                    if (root/name).exists():
                        archive.write(root/name, name)
            with (root/'folded.zip').open('rb') as stream:
                audit(stream, 'macOS', require_folded=True)
            with self.assertRaisesRegex(AssertionError, 'sha1 files did not exercise folded aliases'):
                audit(root/'results.zip', 'macOS', require_folded=True)
            skipped = {}
            for name in ('switch-stopped.txt', 'checkout-publication.txt'):
                skip = [line.partition(' PASS ')[0] + ' SKIP distinct names' if ' PASS ' in line else line
                        for line in data[name]]
                skipped[name] = '\n'.join(skip)
                (root/name).write_text(skipped[name])
                audit(root, 'macOS')
                with self.assertRaisesRegex(AssertionError, name + ': .*folded checks skipped'):
                    audit(root, 'macOS', require_folded=True)
                (root/name).write_text('\n'.join(data[name]))
            for name, text in skipped.items():
                (root/name).write_text(text)
            aliases.write_text(original)
            with self.assertRaisesRegex(AssertionError, 'names-stopped.txt: .*switch-stopped.txt: .*checkout-publication.txt:'):
                audit(root, 'macOS', require_folded=True)
            with self.assertRaisesRegex(AssertionError, 'import-format.txt: .*helper-export.txt:'):
                audit(root)
            with self.assertRaisesRegex(AssertionError, 'unknown runner'):
                audit(root, 'Darwin')
            for name in ('names-pairs.txt', 'names-stopped.txt', 'trace-gates.txt', 'storage-closes.txt',
                         'clone-recursive.txt', 'switch-stopped.txt', 'checkout-publication.txt', 'helper-archive.txt'):
                with patch.object(zipfile.ZipFile, 'namelist', return_value=[*data, name]):
                    with self.assertRaisesRegex(AssertionError, f'expected one {name}'):
                        audit(root/'results.zip')
                (root/name).unlink()
            with self.assertRaisesRegex(AssertionError, 'names-stopped.txt: .*names-pairs.txt: .*trace-gates.txt: .*storage-closes.txt: .*clone-recursive.txt:'):
                audit(root)
            (root/'interrupt.txt').unlink()
            (root/'overlap.txt').write_text('')
            with self.assertRaisesRegex(AssertionError, 'overlap.txt: .*interrupt.txt:'):
                audit(root)
            with patch.object(zipfile.ZipFile, 'namelist', return_value=[*data, 'interrupt.txt']):
                with self.assertRaisesRegex(AssertionError, 'expected one interrupt.txt'):
                    audit(root/'results.zip')


    @patch('overlap_results.MAX_LOG_BYTES', 32768)
    @patch('overlap_results.print')
    def test_oversized_log_does_not_hide_siblings(self, output):
        with TemporaryDirectory() as tmp:
            path = Path(tmp)/'results.zip'
            with zipfile.ZipFile(path, 'w', compression=zipfile.ZIP_DEFLATED) as archive:
                archive.writestr('names-stopped.txt', b'x' * 32769)
                archive.writestr('names-pairs.txt', '\n'.join(references()))
            with self.assertRaisesRegex(AssertionError, 'names-stopped.txt: oversized overlap log'):
                audit(path)
            output.assert_called_once_with('names-pairs.txt', '340 reference pairs, 1360 orders')

    @patch('overlap_results.print')
    def test_broken_member_does_not_hide_other_failures(self, output):
        with TemporaryDirectory() as tmp:
            path = Path(tmp)/'results.zip'
            with zipfile.ZipFile(path, 'w', compression=zipfile.ZIP_DEFLATED) as archive:
                archive.writestr('overlap.txt', '\n'.join(registry()))
                archive.writestr('path-overlap.txt', '\n'.join(schedules()))
            data = bytearray(path.read_bytes())
            offset = data.index(b'overlap.txt') + len(b'overlap.txt')
            data[offset] |= 6  # Reserved DEFLATE block type.
            path.write_bytes(data)
            with self.assertRaisesRegex(AssertionError, 'overlap.txt: .*interrupt.txt:'):
                audit(path)
            output.assert_called_once_with('path-overlap.txt', '16 path schedules, 32 checkpoints')


if __name__ == '__main__':
    unittest.main()
