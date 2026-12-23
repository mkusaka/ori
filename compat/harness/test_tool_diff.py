#!/usr/bin/env python3
"""Compare the Rust `test_tool` example with upstream's `test-tool`.

1. Runs unmodified upstream scripts with a `test-tool` that hands the ported
   subcommands to the Rust example and everything else to upstream.
2. Replays every recorded invocation, hand-written cases, and seeded random
   ones on both programs and compares stdout, stderr and the exit code.

The upstream tree is only read: the scripts run from a tree of symlinks.
usage: test_tool_diff.py --rust target/debug/examples/test_tool
"""
import argparse, json, os, random, re, shlex, subprocess, sys, tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ["t0040-parse-options.sh", "t6601-path-walk.sh"]
PORTED = ["early-scan-options", "parse-options", "parse-options-flags", "parse-subcommand", "path-walk", "string-list"]
ABBREV = "GIT_TEST_DISALLOW_ABBREVIATED_OPTIONS"
SHIM = """#!/usr/bin/env python3
import json, os, sys
args = sys.argv[1:]
if args and args[0] in {ported!r}:
    with open({log!r}, "a") as fh:
        fh.write(json.dumps([args, os.environ.get({abbrev!r})]) + "\\n")
    os.execv({rust!r}, [{rust!r}] + args)
os.execv({c!r}, ["test-tool"] + args)
"""
# BUG() reports the source position, which differs by design.
BUG_POS = re.compile(rb"^BUG: [^:]+:\d+:", re.M)

CASES = """
parse-options
parse-options --help
parse-options --help --yes
parse-options -h --yes
parse-options -bh
parse-options -b-foo
parse-options -b-
parse-options -
parse-options ''
parse-options --
parse-options -- --yes
parse-options --end-of-options -- a
parse-options -x
parse-options -bx
parse-options --nope=1
parse-options --nope a
parse-options --=3
parse-options --n
parse-options --no
parse-options --no-
parse-options --no-no-
parse-options --no-n
parse-options --no-no-d
parse-options --no-f
parse-options --no-file=x
parse-options --no-string --no-list --no-abbrev --no-expect
parse-options --no-longhelp
parse-options --longhel
parse-options --git-completion-helper
parse-options --git-completion-helper-all
parse-options --git-completion-helper a
parse-options-flags cmd --git-completion-helper
parse-options-flags cmd --git-completion-helper-all
parse-subcommand cmd --git-completion-helper-all
parse-subcommand cmd --help-all
parse-options --abbrev
parse-options --abbrev=0
parse-options --abbrev=1
parse-options --abbrev=
parse-options --abbrev=3x
parse-options --abbrev=-5
parse-options --abbrev=99999999999
parse-options --abbrev=99999999999999999999
parse-options -i ''
parse-options -i x
parse-options -i 0x1F
parse-options -i 0x
parse-options -i 017
parse-options -i 08
parse-options -i 0b101
parse-options -i ' 5'
parse-options -i '5 '
parse-options -i +5
parse-options -i -2g
parse-options -i 2g
parse-options -i 2147483647
parse-options -i 2147483648
parse-options -i 99999999999999999999
parse-options -i -99999999999999999999
parse-options -i 5K
parse-options -i 5kk
parse-options -i5
parse-options -i=5
parse-options -j-7k
parse-options -u ''
parse-options -u x
parse-options -u 0x10
parse-options -u +3
parse-options -u 18446744073709551615
parse-options -u 18446744073709551616
parse-options -u 17179869184g
parse-options --no-unsigned
parse-options --u16 64k
parse-options --u16=-1
parse-options --i16 32k
parse-options --i16 -32k
parse-options --no-i16
parse-options -4b
parse-options -b --no-boolean -b
parse-options --yes --yes --no-yes --hidden-bool
parse-options -k 3
parse-options --hidden-i 4
parse-options -5 -4
parse-options -12b34
parse-options -b12
parse-options -1x
parse-options -99999999999999999999
parse-options + a +
parse-options ++
parse-options -+
parse-options -F ''
parse-options -F -
parse-options -F /abs/path
parse-options -F ':(optional)missing-file'
parse-options -F ':(optional)/'
parse-options -F ':(optional)-'
parse-options -F ':(optional)'
parse-options -F a --no-file
parse-options -s a --no-string
parse-options -s ''
parse-options -s 'tab\there'
parse-options -Zfoo
parse-options --alias-target=foo --no-alias-source
parse-options --alias-t foo
parse-options --alias-s foo
parse-options --no-alias-target
parse-options --mode1 --mode1
parse-options --mode1 --mode2=x
parse-options --mode34 --mode1
parse-options --mode34=5
parse-options --no-mode34
parse-options --mode34=3 --mode34=4
parse-options --mode34=3 --no-mode34
parse-options --mode1 -i 4
parse-options -i4 --mode1
parse-options -i1 --mode1
parse-options --mode1 -j1
parse-options --mode2 -7
parse-options -7 --mode2
parse-options --mode2 -Lab
parse-options --mode2 -La
parse-options -L
parse-options --leng=xyz
parse-options -Lfoo --no-length
parse-options --expect
parse-options --expect=foo
parse-options --expect=a:b --expect=a:c
parse-options --no-expect
parse-options --expect='integer: 5' --expect='string: x' -s y
parse-options -no-foo
parse-options -bo
parse-options -bool
parse-options -bbool
parse-options -st
parse-options -int
parse-options -verb
parse-options -ye
parse-options --ambiguous --no-ambiguous
parse-options --ambig
parse-options --no-no-ambiguous
parse-options -vvq --no-verbose --quiet
parse-options -n --no-dry-run -n
parse-options --obsolete=x
parse-options --no-obsolete
parse-options --list
parse-options a b c -- d
parse-options-flags
parse-options-flags nope
parse-options-flags --opt cmd
parse-options-flags -h
parse-options-flags cmd
parse-options-flags cmd -h
parse-options-flags cmd --o 3
parse-options-flags --keep-unknown-opt cmd --o 3
parse-options-flags --keep-unknown-opt cmd -xo3
parse-options-flags --keep-unknown-opt cmd -o3x
parse-options-flags --keep-unknown-opt --keep-argv0 cmd a -x --end-of-options -o 3
parse-options-flags --keep-unknown-opt --stop-at-non-option cmd a
parse-options-flags --keep-dashdash cmd -- -o 3
parse-options-flags --keep-dashdash cmd --end-of-options -o 3
parse-options-flags --stop-at-non-option --keep-argv0 cmd -o 3 - -o 4
parse-options-flags --subcommand-optional cmd
parse-options-flags --no-internal-help cmd --help
parse-options-flags --no-internal-help cmd -oh
parse-subcommand
parse-subcommand -h
parse-subcommand cmd ''
parse-subcommand cmd -
parse-subcommand cmd -x subcmd-one
parse-subcommand cmd -o 3 --no-opt subcmd-one -h
parse-subcommand cmd --subcmd-one
parse-subcommand cmd -subcmd-one
parse-subcommand --subcommand-optional cmd -
parse-subcommand --subcommand-optional --keep-argv0 cmd -o4 x
parse-subcommand --keep-argv0 cmd
early-scan-options
early-scan-options a --no-early=1
early-scan-options '' --wanted
early-scan-options --no-lastarg --wanted
early-scan-options --alias-of-skipped=x --wanted -
early-scan-options --no- --wanted
string-list
string-list sort
string-list nope
"""

WORDS = {
    "parse-options": shlex.split("""
        --yes --no-yes -D --no-doubt --doubt --fear -B -b --boolean --bool --no-bool --or4 --no-or4 -4 --neg-or4
        --no-neg-or4 -i -j -u 5 -3 7k -2 --integer=3 --int=4 --no-integer --i16 --i1=1 --u16=3 --set23 --set --no-set23
        --mode1 --mode2 --mode34=3 --mode34 --no-mode34 -L --length=abc -F --file=x --no-fi -s --str=1 --string2=q --st=z
        -o --longhelp --long --list=a --li=b --no-list -12 -9b + --ambiguous --no-ambiguous --amb --no-amb --abbrev
        --abbrev=9 --abb --no-abbrev -v --verb --no-verbose -n --dry -q -qvb -vvx --no-quiet -A -Zq --alias-t=1 --alias=2
        --no-alias-target --hidden-bool --hidden -k a b - -- --end-of-options --obs --no -bs -bsX -bi3 --nope -x
    """),
    "parse-options-flags": shlex.split("""
        --keep-dashdash --stop-at-non-option --keep-argv0 --keep-unknown-opt --no-internal-help --keep --no-keep-argv0
        cmd cmd cmd -o --opt=1 -o3 -o3x --op 2 --no-opt -x -xo3 a b - -- --end-of-options -h --help --unknown=1
    """),
    "parse-subcommand": shlex.split("""
        --keep-dashdash --keep-argv0 --keep-unknown-opt --subcommand-optional --subcommand-optional cmd cmd cmd cmd
        subcmd-one subcmd-two subcmd -o --opt=1 -o3 --no-opt -x a - -- --end-of-options -h
    """),
    "early-scan-options": shlex.split("""
        --stop-at-non-option --stop-at-found --wanted --want --wanted-value --wanted-value=a --wanted-v --no-wanted
        --skipped-value --skipped-value=b --skip --alias-of-skipped --number --number=3 --optarg --optarg=c --lastarg
        --early-optarg --early-optarg=d --early-lastarg --early-l=e --no-early --early --no-no-early -s --low-level
        --ll-value a - -- --end-of-options --no-number --no-optarg=1
    """),
}


def random_cases(count, seed):
    rng = random.Random(seed)
    for _ in range(count):
        tool = rng.choice(list(WORDS))
        yield [tool] + rng.choices(WORDS[tool], k=rng.randint(1, 6)), rng.choice(["true", "false"])


def run(prog, args, abbrev, cwd):
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    if abbrev is not None:
        env[ABBREV] = abbrev
    p = subprocess.run([prog] + args, cwd=cwd, env=env, input=b"b\na\n\nc\n", capture_output=True, timeout=30)
    return p.returncode, p.stdout, BUG_POS.sub(b"BUG:", p.stderr)


def run_script(script, up, c, rust, tmp, log):
    build = tmp / "build"
    skip = ("t", "helper", "bin-wrappers", "test-tool", "test-results")
    for sub in (".", "t", "t/helper", "bin-wrappers"):
        (build / sub).mkdir(parents=True)
        for entry in (up / sub).iterdir():
            if entry.name not in skip and not entry.name.startswith("trash "):
                (build / sub / entry.name).symlink_to(entry)
    # test-lib.sh takes test-tool from bin-wrappers, or from t/helper.
    for sub in ("t/helper", "bin-wrappers"):
        shim = build / sub / "test-tool"
        shim.write_text(SHIM.format(ported=PORTED, log=str(log), abbrev=ABBREV, rust=str(rust), c=str(c)))
        shim.chmod(0o755)
    out = tmp / "out"
    out.mkdir()
    keep = ("PATH", "HOME", "USER", "LOGNAME", "SHELL", "TMPDIR")
    env = {k: os.environ[k] for k in keep if k in os.environ}
    env.update(TEST_OUTPUT_DIRECTORY=str(out), LANG="C", LC_ALL="C", TEST_NO_MALLOC_CHECK="1")
    p = subprocess.run(["/bin/sh", script], cwd=build / "t", env=env, stdin=subprocess.DEVNULL,
                       capture_output=True, text=True, errors="replace")
    lines = p.stdout.splitlines()
    ok = sum(l.startswith("ok ") for l in lines)
    bad = [l for l in lines if l.startswith("not ok ")]
    print(f"{script} with the Rust test_tool: {ok} ok, {len(bad)} not ok, exit {p.returncode}")
    print("\n".join(bad + (p.stderr.splitlines()[-20:] if p.returncode else [])), end="")
    return p.returncode == 0 and not bad and ok > 0


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rust", type=Path, default=ROOT / "target/debug/examples/test_tool")
    ap.add_argument("--upstream", type=Path, default=Path(os.environ.get("ORI_WORK", ROOT / ".work")) / "upstream")
    ap.add_argument("--random", type=int, default=600)
    ap.add_argument("--seed", type=int, default=1)
    a = ap.parse_args()
    rust, up = a.rust.resolve(), a.upstream.resolve()
    c = up / "t/helper/test-tool"
    good = True
    with tempfile.TemporaryDirectory(prefix="ttdiff") as d:
        groups = {}
        for script in SCRIPTS:
            tmp = Path(d) / script
            tmp.mkdir()
            log = tmp / "log"
            good &= run_script(script, up, c, rust, tmp, log)
            if not log.exists():
                sys.exit(f"{script} did not run the Rust test_tool")
            groups[script] = [json.loads(l) for l in log.read_text().splitlines()]
        listed = [shlex.split(l) for l in CASES.splitlines() if l]
        groups["hand-written"] = [(args, v) for args in listed for v in ("true", "false")]
        groups["random"] = list(random_cases(a.random, a.seed))
        for name, cases in groups.items():
            diffs = 0
            for args, abbrev in cases:
                want, got = (run(str(p), args, abbrev, d) for p in (c, rust))
                if want != got:
                    diffs += 1
                    print(f"DIFF {ABBREV}={abbrev} {shlex.join(args)}\n  upstream {want}\n  rust     {got}")
            print(f"{name}: {len(cases)} invocations compared, {diffs} differ")
            good &= not diffs and bool(cases)
    sys.exit(not good)


if __name__ == "__main__":
    main()
