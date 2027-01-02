#!/usr/bin/env python3
"""Two real writers in one disposable repo. Run with FORI_GIT and FORI set.

    python3 overlap.py [case ...] [-j 3]

Requires cc and locally built, dynamically linked programs on Darwin or Linux.
A tiny test-only file trace pauses a writer at a named operation. No sleeps
choose a schedule. A missing checkpoint is a test error, not a passing race.
"""
import argparse
import hashlib
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import shlex
import shutil
import subprocess as sp
import sys
import tempfile
import time

import writers

ROOT = Path(__file__).resolve().parents[4]
GIT = Path(os.getenv('FORI_GIT', ROOT / '.work/upstream-install/bin/git')).resolve()
TARGET = Path(os.getenv('CARGO_TARGET_DIR', ROOT / 'crates/fori/target'))
FORI = Path(os.getenv('FORI', TARGET / 'debug/fori')).resolve()
TIMEOUT = 60

# The gate directory is an exclusive, one-shot rendezvous even if Git uses
# subprocesses. Keep errno and the original operation/result intact.
TRACE = r'''
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <signal.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#ifdef __APPLE__
#define WRAP(f) static int watch_##f
#define STREAM(f) static FILE *watch_##f
#define REAL(f) f
#define RECORD(f) __attribute__((used,section("__DATA,__interpose"))) \
 static const struct { const void *watch, *original; } pair_##f = { watch_##f, f };
#else
#include <dlfcn.h>
#define WRAP(f) int f
#define STREAM(f) FILE *f
#define REAL(f) ((__typeof__(&f))dlsym(RTLD_NEXT,#f))
#define RECORD(f)
#endif
#ifdef DURABILITY
#include "power_trace.h"
#else
#define power(...) ((void)0)
#define power_fd(...) ((void)0)
#define power_write(...) ((void)0)
#endif
#ifdef IO_ERRORS
#include "io_errors.c"
#else
#define event(op,path) 0
#endif
__attribute__((constructor)) static void loaded(void) {
#ifdef __APPLE__
    // Keep this image interposed without injecting into the submodule script's tools.
    if (getenv("OV_PARENT_ONLY") && unsetenv("DYLD_INSERT_LIBRARIES")) _exit(125);
#endif
    const char *probe = getenv("OV_PROBE");
    if (probe && mkdir(probe,0700)) _exit(125);
}
// prune moves an unreachable loose object aside within its directory.
#define ASIDE(p) (!strncmp(p,"tmp_obj_fori_gone_",18))
static void gate(const char *kind, const char *path) {
    int saved = errno;
    const char *fd = getenv("OV_TRACE_FD");
    const char *op = getenv("OV_OP"), *tail = getenv("OV_PATH");
    if (fd) {
        // Only the session leader is the writer faults.py can wait for.
        if (getpid() != getsid(0)) { errno = saved; return; }
        // Count each kind independently in a fresh process.
        static _Atomic unsigned int count;
        // OV_NTH may list several ordinals of the kind, for one stop each.
        int stop = !op || !*op;
        if (!stop && !strcmp(op,kind)) {
            unsigned long at = atomic_fetch_add(&count,1)+1;
            for (const char *p = getenv("OV_NTH"); p; p = strchr(p,','), p = p ? p+1 : p)
                stop |= strtoul(p,NULL,10) == at;
        }
        if (stop) {
            char line[64];
            int n = snprintf(line,sizeof line,"%s\n",kind);
            if (n <= 0 || n >= sizeof line || write(atoi(fd),line,n) != n) _exit(125);
            if (op && *op) kill(getpid(),SIGSTOP);
        }
        errno = saved;
        return;
    }
    // Only the late-age probe has an optional unlink. If absent, stop at
    // server info publication, which always follows duplicate cleanup.
    if (op && !strcmp(op,"unlink-or-info")) {
        if (!strcmp(kind,"rename")) {
            op = "rename";
            tail = "objects/info/packs";
        } else {
            op = "unlink";
        }
    }
    const char *next = getenv("OV_NEXT_PATH");
    int again = next && !access(getenv("OV_GO"),F_OK);
    if (again) tail = next;
    const char *leaf = strrchr(path,'/');
    leaf = leaf ? leaf+1 : path;
    size_t len = tail ? strlen(tail) : 0;
    // An empty tail names every path.
    int match = !len || (tail[len-1] == '*' ? !strncmp(leaf,tail,len-1) :
        (strlen(path) >= len && (tail[0] != '.' || strstr(path,"pack/pack-")) &&
         !strcmp(path+strlen(path)-len,tail)));
    if (op && match && (!strcmp(op,kind) || (!strcmp(op,"append") && !strcmp(kind,"rename"))) &&
        !mkdir(getenv(again ? "OV_HIT2" : "OV_HIT"),0700)) {
        for (int n = 0; access(getenv(again ? "OV_GO2" : "OV_GO"),F_OK); n++) {
            if (n > 90000) _exit(124);
            usleep(1000);
        }
    }
    errno = saved;
}
#ifdef IO_ERRORS
#define disk_event(op,path) (getenv("OV_IO_DISK") && event(op,path))
#else
#define disk_event(op,path) 0
#endif
/* mkdtemp can create a directory inside libc without calling mkdir. */
#ifdef __APPLE__
static char *watch_mkdtemp(char *template)
#else
char *mkdtemp(char *template)
#endif
{
    if (disk_event("mkdir",template)) return NULL;
    char *path = REAL(mkdtemp)(template);
    if (path) power("image",AT_FDCWD,path,0,NULL);
    return path;
} RECORD(mkdtemp)
WRAP(mkdir)(const char *path, mode_t mode) {
    if (disk_event("mkdir",path)) return -1;
    int r = REAL(mkdir)(path,mode);
    if (!r) power("image",AT_FDCWD,path,0,NULL);
    return r;
} RECORD(mkdir)
WRAP(mkdirat)(int dir,const char *path, mode_t mode) {
    if (disk_event("mkdir",path)) return -1;
    int r = REAL(mkdirat)(dir,path,mode);
    if (!r) power("image",dir,path,0,NULL);
    return r;
} RECORD(mkdirat)
static void deletion(const char *, const char *, const char *);
static void boundary(const char *op, const char *phase, const char *path) {
    const char *dir = getenv("OV_MOVE_DIR");
    if (dir && !strcmp(op,"rename")) deletion(dir,phase,path);
    // Record the installed generation without opening or linking into either stack.
    dir = getenv("OV_LINKED_PUBLICATIONS");
    // Merge also installs objects relative to directory descriptors. Only
    // the reftable writer participates in this publication sequence.
    if (!dir) {
        dir = getenv("OV_TABLE_PUBLICATIONS");
        if (dir && !strstr(path,"/.git/reftable/")) return;
    }
    if (dir && !strcmp(phase,"rename-after")) {
        int saved = errno;
        static _Atomic unsigned seq;
        char receipt[4096];
        struct stat st;
        if (lstat(path,&st) || !S_ISREG(st.st_mode)) _exit(125);
        int n = snprintf(receipt,sizeof receipt,"%s/%u-%s-%llu-%llu",dir,atomic_fetch_add(&seq,1),op,
                         (unsigned long long)st.st_dev,(unsigned long long)st.st_ino);
        if (n < 0 || n >= sizeof receipt || symlink(path,receipt)) _exit(125);
        errno = saved;
    }
}
#define TWO(f) WRAP(f)(const char *a, const char *b) { \
    if (event(#f,b)) return -1; \
    boundary(#f,"rename-before",b); gate(#f,b); int r = REAL(f)(a,b); \
    if (!r) { power(#f,AT_FDCWD,b,AT_FDCWD,a); gate("after-" #f,b); boundary(#f,"rename-after",b); } return r; } RECORD(f)
TWO(rename)
TWO(link)
WRAP(linkat)(int x, const char *a, int y, const char *b, int flags) {
    if (event("link",b)) return -1;
    gate("link",b); int r = REAL(linkat)(x,a,y,b,flags);
    if (!r) { power("link",y,b,x,a); gate("after-link",b); boundary("link","rename-after",b); } return r;
}
RECORD(linkat)
// The linked-worktree matrix also follows deletions in child processes.
static void deletion(const char *dir, const char *phase, const char *path) {
    int saved = errno;
    static _Atomic unsigned seq;
    char marker[4096];
    int n = snprintf(marker,sizeof marker,"%s/%s-%ld-%u",dir,phase,(long)getpid(),atomic_fetch_add(&seq,1));
    if (n < 0 || n >= sizeof marker || symlink(path,marker)) _exit(125);
    struct stat st;
    for (int i=0; !lstat(marker,&st); i++) {
        if (i > 60000) _exit(124);
        usleep(1000);
    }
    errno = saved;
}
WRAP(unlink)(const char *p) {
    if (getenv("OV_IO_UNLINK") && event("unlink",p)) { gate("failed-unlink",p); return -1; }
    const char *dir = getenv("OV_DELETE_DIR");
    int saved = errno;
    struct stat st;
    if (dir && lstat(p,&st)) dir = NULL;
    if (dir) deletion(dir,"before",p);
    errno = saved;
    gate("unlink",p); int r = REAL(unlink)(p);
    if (!r) { power("unlink",AT_FDCWD,p,0,NULL); gate("after-unlink",p); }
    if (dir && !r) deletion(dir,"after",p);
    return r;
}
RECORD(unlink)
static const char *at_path(int, const char *, char *);
WRAP(unlinkat)(int fd, const char *p, int flags) {
    char buf[4096];
    size_t len = strlen(p);
    const char *path = (getenv("OV_IO_UNLINK_AT") || ASIDE(p) || (len >= 5 && !strcmp(p+len-5,".lock"))) ? at_path(fd,p,buf) : p;
    if (getenv("OV_IO_UNLINK") && event("unlink",path)) {
        if (!strcmp(p,".git")) gate("failed-unlinkat",p);
        return -1;
    }
    const char *dir = getenv("OV_DELETE_DIR");
    int saved = errno;
    struct stat st;
    if (dir && fstatat(fd,p,&st,AT_SYMLINK_NOFOLLOW)) dir = NULL;
    if (dir) deletion(dir,"before",ASIDE(p) ? path : p);
    errno = saved;
    gate("unlink",path);
    int r = REAL(unlinkat)(fd,p,flags);
    if (!r) { power("unlink",fd,p,0,NULL); gate("after-unlink",path); }
    if (dir && !r) deletion(dir,"after",ASIDE(p) ? path : p);
    return r;
}
RECORD(unlinkat)
WRAP(rmdir)(const char *p) {
    if (disk_event("unlink",p) || (getenv("OV_IO_UNLINK") && !getenv("OV_IO_DISK") && event("rmdir",p))) return -1;
    const char *dir = getenv("OV_MOVE_DIR");
    if (dir) deletion(dir,"rmdir-before",p);
    int r = REAL(rmdir)(p);
    if (!r) power("unlink",AT_FDCWD,p,0,NULL);
    if (dir && !r) deletion(dir,"rmdir-after",p);
    return r;
}
RECORD(rmdir)
WRAP(renameat)(int x,const char *a,int y,const char *b) {
    if (event("rename",b)) return -1;
    boundary("rename","rename-before",b);
    if (ASIDE(b)) gate("rename",b);
    int r = REAL(renameat)(x,a,y,b);
    if (!r) { power("rename",y,b,x,a); if (ASIDE(b)) gate("after-rename",b); boundary("rename","rename-after",b); }
    return r;
}
RECORD(renameat)
#ifdef __APPLE__
#define EXCLUSIVE renameatx_np
#else
#define EXCLUSIVE renameat2
#endif
#define MOVE(f) WRAP(f)(int x,const char *a,int y,const char *b,unsigned int flags) { \
    if (event("rename",b)) return -1; \
    boundary("rename","rename-before",b); gate("before-exclusive",b); int r = REAL(f)(x,a,y,b,flags); \
    if (!r) { power("rename",y,b,x,a); if (!strncmp(b,".migrated-",10)) gate("after-legacy",a); \
        gate("after-exclusive",b); \
        const char *slash = strrchr(b,'/'); \
        if (!strcmp(slash ? slash+1 : b,"gc.pid")) gate("after-rename",b); \
        boundary("rename","rename-after",b); } return r; } RECORD(f)
MOVE(EXCLUSIVE)
#define FOPEN(f) STREAM(f)(const char *p, const char *mode) { \
    FILE *file = REAL(f)(p,mode); if (file && *mode == 'a') gate("append",p); return file; } RECORD(f)
FOPEN(fopen)
#define OPEN(f) WRAP(f)(const char *p, int flags, ...) { \
    int r; \
    if (flags & O_CREAT) { \
        va_list ap; va_start(ap,flags); int mode = va_arg(ap,int); va_end(ap); \
        if (getenv("OV_IO_CREATE") && event("create",p)) return -1; \
        gate("create",p); r = REAL(f)(p,flags,mode); if (r >= 0) gate("after-create",p); \
    } else { gate("open",p); r = REAL(f)(p,flags); } \
    if (r >= 0 && (flags & (O_CREAT|O_TRUNC))) power_fd("image",r); \
    if (r >= 0 && (flags & O_APPEND)) gate("append",p); return r; } RECORD(f)
OPEN(open)
// Descriptor-relative lock creation must reach the same gates as open().
static const char *at_path(int dir, const char *p, char *path) {
    if (dir == AT_FDCWD || *p == '/') return p;
    int saved = errno;
#ifdef __APPLE__
    if (fcntl(dir,F_GETPATH,path)) { errno = saved; return p; }
#else
    char name[64];
    snprintf(name,sizeof name,"/proc/self/fd/%d",dir);
    ssize_t n = readlink(name,path,4095);
    if (n < 0) { errno = saved; return p; }
    path[n] = 0;
#endif
    size_t len = strlen(path);
    if (len + strlen(p) + 2 > 4096) _exit(125);
    path[len] = '/'; strcpy(path+len+1,p);
    errno = saved;
    return path;
}
#define OPENAT(f) WRAP(f)(int dir, const char *p, int flags, ...) { \
    if (!(flags & O_CREAT)) { int r = REAL(f)(dir,p,flags); \
        if (r >= 0 && (flags & O_TRUNC)) power_fd("image",r); return r; } \
    va_list ap; va_start(ap,flags); int mode = va_arg(ap,int); va_end(ap); \
    char buf[4096]; const char *path = at_path(dir,p,buf); \
    if (getenv("OV_IO_CREATE") && event("create",path)) return -1; \
    gate("create",path); int r = REAL(f)(dir,p,flags,mode); \
    if (r >= 0) { power_fd("image",r); gate("after-create",path); } return r; } RECORD(f)
OPENAT(openat)
#ifndef __APPLE__
OPENAT(openat64)
OPEN(open64)
#ifdef __GLIBC__
// Git's git_open_cloexec uses runtime flags and 64-bit file offsets.
// Keep glibc's fortified two-argument check when forwarding the call.
WRAP(__open64_2)(const char *p, int flags) {
    gate("open",p);
    return REAL(__open64_2)(p,flags);
}
#endif
FOPEN(fopen64)
#endif
'''


def build_trace(base, *, io_errors=False, durability=False):
    lib = base / 'trace.so'
    darwin = sys.platform == 'darwin'
    flags = ['-dynamiclib'] if darwin else ['-shared', '-ldl']
    if io_errors or durability:
        flags += ['-DIO_ERRORS', '-I', str(Path(__file__).resolve().parent)]
    if durability:
        flags += ['-DDURABILITY']
    if darwin and os.uname().machine == 'arm64':
        # Git's shell helpers can run arm64e system tools. Each compiler pass needs its own input.
        with tempfile.NamedTemporaryFile(dir=base, suffix='.c') as source:
            source.write(TRACE.encode())
            source.flush()
            sp.run(['cc', '-fPIC', '-arch', 'arm64', '-arch', 'arm64e', source.name, '-o', lib, *flags], check=True)
        arches = sp.check_output(['lipo', '-archs', lib]).split()
        if not {b'arm64', b'arm64e'}.issubset(arches):
            raise RuntimeError(('missing trace architecture', arches))
    else:
        sp.run(['cc', '-fPIC', '-x', 'c', '-', '-o', lib, *flags], input=TRACE.encode(), check=True)
    return {'DYLD_INSERT_LIBRARIES' if darwin else 'LD_PRELOAD': str(lib)}


def require_dynamic(exe, trace, base):
    # A static PIE can look like a shared library but ignore LD_PRELOAD.
    # Test the loader itself before creating any fixtures.
    probe = base / 'loaded'
    result = sp.run([exe, '--version'], cwd=base, stdout=sp.DEVNULL, timeout=TIMEOUT,
                    env=dict(os.environ, **trace, OV_PROBE=str(probe)))
    if not probe.is_dir():
        raise SystemExit(f'{exe} needs a dynamic build for file interposition')
    probe.rmdir()
    result.check_returncode()


def check(ok, detail):
    if not ok:
        raise AssertionError(detail)


def argv(exe, cmd):
    return [exe, *(shlex.split(cmd) if isinstance(cmd, str) else cmd)]


def stderr_excerpt(msg, limit):
    # dyld lists the attempted paths and loader reasons after the library name.
    return msg if b'dyld[' in msg else msg[:limit]


class Repo:
    def __init__(self, base, exe, trace, table, seed=None, *, algorithm=None, existing=None):
        self.base, self.exe, self.trace = base, exe, trace
        self.upstream = existing.git if existing else GIT
        self.root = existing.root if existing else base / 'repo'
        base.mkdir(parents=True, exist_ok=True)
        if not existing:
            self.root.mkdir()
        self.dot = self.root / '.git'
        self.packs = self.dot / 'objects/pack'
        self.env = dict(HOME=str(base), PATH=str(GIT.parent) + os.pathsep + os.defpath,
                        GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull,
                        GIT_CONFIG_COUNT='2', GIT_CONFIG_KEY_0='maintenance.auto', GIT_CONFIG_VALUE_0='false',
                        GIT_CONFIG_KEY_1='gc.auto', GIT_CONFIG_VALUE_1='0',
                        GIT_AUTHOR_NAME='Overlap', GIT_AUTHOR_EMAIL='test@example.org',
                        GIT_COMMITTER_NAME='Overlap', GIT_COMMITTER_EMAIL='test@example.org',
                        GIT_AUTHOR_DATE='1750000000 +0000', GIT_COMMITTER_DATE='1750000000 +0000',
                        GIT_EDITOR=':', GIT_SEQUENCE_EDITOR=':', GIT_TERMINAL_PROMPT='0',
                        GIT_NO_LAZY_FETCH='1', LC_ALL='C', TZ='UTC')
        if existing:
            self.env = existing.env
        elif seed:
            shutil.copytree(seed.root, self.root, dirs_exist_ok=True)
            self.a, self.b = seed.a, seed.b
        else:
            init = 'init -q -b main --ref-format=' + ('reftable' if table else 'files')
            self.git(init + (' --object-format=' + algorithm if algorithm else ''))
            self.a = self.commit('one')
            self.b = self.commit('two')
        self.refusal = None
        self.errors = []
        self.detail = []
        self.extra = {}
        self.at_gate = set()

    def run(self, cmd, data=b'', exe=GIT, cwd=None):
        return sp.run(argv(exe, cmd), cwd=cwd or self.root, env=self.env, input=data,
                      capture_output=True, timeout=TIMEOUT)

    def git(self, cmd, data=b'', cwd=None):
        p = self.run(cmd, data, cwd=cwd)
        check(not p.returncode, (cmd, p.returncode, p.stderr[:400]))
        return p.stdout.rstrip(b'\n')

    def oid(self, ref='HEAD'):
        return self.git('rev-parse --verify ' + ref).decode()

    def commit(self, name):
        (self.root / name).write_text(name + '\n')
        self.git('add ' + name)
        self.git('commit -qm ' + name)
        return self.oid()

    def expect(self, ok, detail):
        if not ok:
            self.errors.append(detail)

    def overlap(self, first, point, second, *, pause_candidate=False, stdin=b'', other_input=b'',
                held=(), receipt=None, success=(True, True), expected_stdout=None, next_gate=None, gate_dir=None,
                failed_peer=None, expected_status=None, before_peer=None):
        """1 start, 2 intercept exactly point, 3 complete peer + receipt, 4 release."""
        op, path = point.split(' ', 1)
        gate_dir = gate_dir or self.base
        hit, go = gate_dir / 'hit', gate_dir / 'go'
        left, right = (self.exe, self.upstream) if pause_candidate else (self.upstream, self.exe)
        env = dict(self.env, **self.trace, OV_OP=op, OV_PATH=path, OV_HIT=str(hit), OV_GO=str(go))
        hit2, go2 = gate_dir / 'hit2', gate_dir / 'go2'
        if next_gate:
            env.update(OV_NEXT_PATH=next_gate[0], OV_HIT2=str(hit2), OV_GO2=str(go2))
        source = gate_dir / 'input'
        source.write_bytes(stdin)
        with source.open('rb') as inp, sp.Popen(argv(left, first), cwd=self.root, env=env,
                                              stdin=inp, stdout=sp.PIPE, stderr=sp.PIPE) as p:
            try:
                def wait_for(marker, label):
                    end = time.monotonic() + TIMEOUT
                    while not marker.exists():
                        if p.poll() is not None:
                            err = stderr_excerpt(p.communicate()[1], 400)
                            raise AssertionError((first, 'missed ' + label, p.returncode, err))
                        check(time.monotonic() < end, (first, 'timeout at ' + label))
                        time.sleep(.003)
                wait_for(hit, point)
                self.at_gate = {str(f.relative_to(self.dot)) for f in self.dot.rglob('*.lock')}
                guards = {self.dot / f: (self.dot / f).stat().st_ino for f in held}
                if before_peer:
                    before_peer()
                q = self.run(second, other_input, right)
                for file, ino in guards.items():
                    self.expect(file.exists() and file.stat().st_ino == ino, 'foreign lock replaced: ' + file.name)
                if receipt and not q.returncode:
                    receipt()
                if failed_peer and q.returncode:
                    failed_peer(q)
                if next_gate and not q.returncode:
                    go.touch()
                    wait_for(hit2, next_gate[0])
                    next_gate[1]()
            finally:
                go.touch()
                if next_gate:
                    go2.touch()
                try:
                    out, err = p.communicate(timeout=TIMEOUT)
                except sp.TimeoutExpired:
                    p.kill()
                    p.communicate()
                    raise
        self.gated_stderr = err
        normal = (0, 1, 2, 128, 129, 255)
        first_codes = normal if expected_status is None else (expected_status,)
        for cmd, status, msg, want, allowed in zip((first, second), (p.returncode, q.returncode),
                                                   (err, q.stderr), success, (first_codes, normal)):
            self.detail.append(str(status))
            self.expect(status in allowed, f'{cmd}: abnormal status {status}')
            if want is not None and (status == 0) != want:
                self.errors.append(f'{cmd}: exit {status} {stderr_excerpt(msg, 180)!r}')
        if expected_stdout is not None:
            self.expect(out == expected_stdout, f'{first}: wrong body {out[:120]!r}')
        return p.returncode, q.returncode

    def snapshot(self, cwd=None):
        # Neither pack names nor reftable filenames are receipts. Ask Git to
        # enumerate logical data and independently verify the on-disk copies.
        state = {}
        for key, cmd in [('refs', 'for-each-ref --format=%(refname):%(objectname):%(symref)'),
                         ('HEAD', 'rev-parse --verify HEAD'), ('index', 'ls-files -s -z'),
                         ('logs', 'reflog show --all --format=%gD:%H'),
                         ('objects', 'cat-file --batch-all-objects --batch-check')]:
            p = self.run(cmd, cwd=cwd)
            self.expect(not p.returncode, f'{key}: {p.stderr[:180]!r}')
            state[key] = sorted(p.stdout.splitlines()) if key in ('objects', 'logs') else p.stdout
        sym = self.run('symbolic-ref -q HEAD', cwd=cwd)
        # Only exit 1 with no output means detached. A failed observer is not a receipt.
        self.expect(sym.returncode == (0 if sym.stdout else 1), f'symbolic HEAD: {sym.returncode} {sym.stderr[:180]!r}')
        state['sym'] = sym.stdout
        fsck = self.run('fsck --full --strict', cwd=cwd)
        self.expect(not fsck.returncode, f'fsck {fsck.returncode}: {(fsck.stderr + fsck.stdout)[:300]!r}')
        return state

    def verify(self):
        state = self.snapshot()
        for cmd, pattern in [('multi-pack-index verify', 'objects/pack/multi-pack-index*'),
                             ('commit-graph verify', 'objects/info/commit-graph*')]:
            if not any(self.dot.glob(pattern)):
                continue
            p = self.run(cmd)
            self.expect(not p.returncode, f'{cmd}: {p.stderr[:180]!r}')
        for idx in self.packs.glob('pack-*.idx'):
            p = self.run(['verify-pack', idx])
            self.expect(not p.returncode, f'pack: {p.stderr[:180]!r}')
        self.expect(not list(self.dot.rglob('*.lock')), 'leftover lock')
        state.update(self.extra)
        return state


CASES = {}


def case(name, table=False):
    def register(fn):
        if name in CASES:
            raise ValueError(f'duplicate overlap case: {name}')
        CASES[name] = (fn, table)
        return fn
    return register


def contest(name, table=False):
    """Stop each writer in turn, with each client in the stopped role."""
    def register(fn):
        for reverse in (False, True):
            for candidate in (False, True):
                label = name + ('-reverse' if reverse else '') + ('-fori' if candidate else '-git')

                @case(label, table)
                def run(r, reverse=reverse, candidate=candidate):
                    def race(a, b, point, *held, both=False):
                        first, peer = (b, a) if reverse else (a, b)
                        r.overlap(first, point, peer, pause_candidate=candidate, held=held, success=(True, both))
                    fn(r, race, reverse)
        return fn
    return register


@contest('index-flags')
def index_flags(r, race, reverse):
    (r.root / 'one').write_text('changed')
    race('add one', 'update-index --assume-unchanged two', 'rename /index', 'index.lock')
    r.extra['flags'] = r.git('ls-files -v')
    r.expect(r.git('show :one') == (b'one' if reverse else b'changed'), 'wrong staged content')
    r.expect((b'h two' in r.extra['flags']) == reverse, 'wrong assume-unchanged bit')


@contest('packed-delete')
def packed_delete(r, race, reverse):
    r.git('branch old')
    r.git('tag stale')
    r.git('pack-refs --all')
    race('branch -D old', 'tag -d stale', 'rename packed-refs', 'packed-refs.lock')
    r.expect(r.oid('old' if reverse else 'stale') == r.b, 'peer ref lost')
    r.extra['packed'] = (r.dot / 'packed-refs').read_bytes()


@contest('table-create', True)
def table_create(r, race, reverse):
    race('branch side', 'tag saved', 'rename tables.list', 'reftable/tables.list.lock')
    r.expect(r.oid('saved' if reverse else 'side') == r.b, 'missing winner')


@contest('config-unset')
def config_unset(r, race, reverse):
    r.git('config overlap.key old')
    race('config overlap.key new', 'config --unset overlap.key', 'rename /config', 'config.lock')
    r.extra['config'] = r.run('config --get-all overlap.key').stdout
    r.expect(r.extra['config'] == (b'' if reverse else b'new\n'), 'wrong key')


@contest('fetch-append-tag')
def fetch_append_tag(r, race, reverse):
    r.git('tag saved ' + r.a)
    race('fetch --append . main', 'fetch --append . tag saved', 'append FETCH_HEAD', both=True)
    r.extra['fetch'] = (r.dot / 'FETCH_HEAD').read_bytes().splitlines()
    ids = [line.split(b'\t')[0].decode() for line in r.extra['fetch']]
    r.expect(ids == ([r.b, r.a] if reverse else [r.a, r.b]), ids)


@contest('depth-boundary')
def depth_boundary(r, race, reverse):
    r.git('clone -q . ../source')
    r.git('remote add origin ../source')
    race('fetch --depth=1 origin main', 'fetch --depth=2 origin main', 'rename /shallow', 'shallow.lock')
    r.extra['shallow'] = (r.dot / 'shallow').read_bytes()
    r.expect(r.extra['shallow'].strip().decode() == (r.a if reverse else r.b), 'wrong shallow boundary')
    r.extra['fetch'] = (r.dot / 'FETCH_HEAD').read_bytes()


@contest('sparse-rules')
def sparse_rules(r, race, reverse):
    r.git('sparse-checkout set --cone initial')
    race('sparse-checkout set first', 'sparse-checkout add second', 'rename info/sparse-checkout',
         'info/sparse-checkout.lock')
    r.extra['rules'] = (r.dot / 'info/sparse-checkout').read_bytes()
    r.expect(r.git('sparse-checkout list') == (b'initial\nsecond' if reverse else b'first'), 'wrong rules')


@contest('registration-lock')
def registration_lock(r, race, reverse):
    r.git('worktree add --detach ../linked HEAD')
    path = 'worktrees/linked/locked'
    # Git creates the marker directly; fori links the completed reason into place.
    gate = 'after-link ' if r.exe != GIT and r.name.endswith('-fori') else 'after-create '
    race('worktree lock --reason a ../linked', 'worktree lock --reason b ../linked', gate + path, path)
    r.extra['locked'] = (r.dot / path).read_bytes()
    r.expect(r.extra['locked'].strip() == (b'b' if reverse else b'a'), 'wrong lock owner')
    r.extra['linked'] = r.snapshot(r.base / 'linked')


@contest('merge-finish')
def merge_finish(r, race, reverse):
    r.git('switch -qc side HEAD~')
    side = r.commit('other')
    r.git('switch -q main')
    r.git('merge --no-commit side')
    (r.dot / 'MERGE_MSG').write_text('right\n')
    race('commit -qm left', 'merge --continue', 'rename refs/heads/main',
         'refs/heads/main.lock', 'MERGE_HEAD', 'MERGE_MSG')
    r.expect(r.git('log -1 --format=%s') == (b'right' if reverse else b'left'), 'wrong winner')
    r.expect(r.oid('HEAD^2') == side and not list(r.dot.glob('MERGE_*')), 'bad merge state')


@contest('sequence-start')
def sequence_start(r, race, reverse):
    r.commit('base')
    r.git('switch -qc side')
    r.commit('third')
    r.commit('fourth')
    r.git('switch -q main')
    race('cherry-pick side~ side', 'revert --no-edit HEAD HEAD~', 'rename sequencer/todo',
         'sequencer/todo.lock', 'sequencer/head')
    r.expect(not (r.dot / 'sequencer').exists(), 'unfinished sequence')
    r.expect(r.oid('HEAD^{tree}') == r.oid(('HEAD~4' if reverse else 'side') + '^{tree}'), 'wrong sequence tree')


@case('stash-pop-pack')
@case('stash-pop-expire-table', True)
def stash_pop(r):
    r.git('worktree add -q -b restore ../restore')
    (r.root / 'one').write_text('A\n')
    r.git('stash push -qm A')
    first = r.oid('refs/stash')
    pop = '-C ../restore stash pop -q'
    if r.name == 'stash-pop-pack':
        (r.root / 'one').write_text('B\n')

        def restore():
            second = r.oid('refs/stash')
            check(second != first, 'stash did not advance')
            if r.exe != GIT:
                check(f'{first} refs/stash\n'.encode() in (r.dot / 'packed-refs').read_bytes(), 'missing packed A')
            r.git('pack-refs --all')
            r.git(pop)
            check(f'{second} refs/stash\n'.encode() in (r.dot / 'packed-refs').read_bytes(), 'missing packed B')
            check(r.oid('refs/stash') == first, 'pop did not restore A')

        # Compare against a fresh Git pack. The delayed candidate must not
        # prune the restored A on the strength of its superseded packed file.
        point = 'create ' if r.exe == GIT else 'after-unlink '
        r.overlap('pack-refs --all', point + 'packed-refs.lock', 'stash push -qm B',
                  pause_candidate=True, receipt=restore)
        check(r.oid('refs/stash') == first and r.git('stash list --format=%H') == first.encode(), 'lost pop')
        restored = b'B\n'
    else:
        # Git reads the stack after the pop; fori must revalidate its earlier listing.
        point = 'open tables.list' if r.exe == GIT else 'create tables.list.lock'

        def absent():
            for cmd in ('show-ref --quiet --verify refs/stash', 'reflog exists refs/stash'):
                check(r.run(cmd).returncode == 1, 'unexpected final stash: ' + cmd)

        r.overlap('reflog expire --all --expire=never --expire-unreachable=never',
                  point, pop, pause_candidate=True, receipt=absent)
        absent()
        restored = b'A\n'
    check((r.base / 'restore/one').read_bytes() == restored, 'wrong popped worktree')
    check(r.git('-C ../restore rev-parse :one') == r.git('rev-parse HEAD:one'), 'wrong popped index')


@case('autostash-peer-edit')
def autostash_peer_edit(r):
    r.git('switch -qc upstream')
    r.commit('upstream')
    r.git('switch -q main')
    head = r.commit('local')
    path = r.root / 'one'
    path.write_bytes(b'captured edit\n')
    control = r.exe == r.upstream
    before = r.snapshot()
    action = 'create' if control else 'rename'
    r.overlap('rebase --autostash upstream', action + ' rebase-merge/autostash', 'rev-parse HEAD',
              pause_candidate=True, success=(control, True),
              before_peer=lambda: path.write_bytes(b'peer edit\n'))
    receipt = r.dot / 'rebase-merge/autostash'
    if control:
        r.expect(path.read_bytes() == b'captured edit\n' and not receipt.exists(), 'reference interleaving changed')
    else:
        r.expect(path.read_bytes() == b'peer edit\n', 'autostash replaced a peer edit')
        r.expect(r.git('show ' + receipt.read_text().strip() + ':one') == b'captured edit', 'lost autostash input')
        # The reference completes the rebase. Compare the refusal with its own preimage.
        after = r.snapshot()
        r.expect(not compare(dict(after, objects=before['objects']), before) and r.oid() == head,
                 'autostash refusal changed repository state')
        r.refusal = after


@case('stash-cleanup-peer-edit')
def stash_cleanup_peer_edit(r):
    path = r.root / 'one'
    path.write_bytes(b'captured edit\n')
    (r.root / 'extra').write_bytes(b'untracked\n')
    before = r.git('ls-files --stage')
    control = r.exe == r.upstream
    r.overlap('stash push -u -- one extra', 'unlink extra', 'rev-parse --verify refs/stash',
              pause_candidate=True, success=(control, True),
              before_peer=lambda: path.write_bytes(b'peer edit\n'))
    r.expect(r.git('show refs/stash:one') == b'captured edit', 'lost captured stash input')
    if control:
        r.expect(path.read_bytes() == b'one\n', 'reference interleaving changed')
    else:
        r.expect(path.read_bytes() == b'peer edit\n', 'stash cleanup replaced a peer edit')
        r.expect(r.git('ls-files --stage') == before, 'stash cleanup changed the index after refusal')
        r.refusal = r.snapshot()


@case('stash-keep-peer-edit')
def stash_keep_peer_edit(r):
    (r.root / 'one').write_bytes(b'staged\n')
    r.git('add one')
    path = r.root / 'two'
    control = r.exe == r.upstream
    # The cleaned index is installed, the staged files have not come back yet.
    r.overlap('stash push --keep-index', 'create one', 'rev-parse HEAD', pause_candidate=True,
              before_peer=lambda: path.write_bytes(b'peer edit\n'))
    r.expect((r.root / 'one').read_bytes() == b'staged\n', 'staged change not kept')
    if not control:
        r.expect(path.read_bytes() == b'peer edit\n', 'keep-index replaced a peer edit')
        r.refusal = r.snapshot()


@case('stash-push-race')
@case('stash-push-race-table', True)
def stash_push_race(r):
    r.git('worktree add -q -b peer ../peer')
    (r.root / 'one').write_text('A\n')
    (r.base / 'peer/two').write_text('B\n')
    gate = 'tables.list.lock' if (r.dot / 'reftable').exists() else 'refs/stash.lock'
    r.overlap('stash push -qm A', 'create ' + gate, '-C ../peer stash push -qm B', pause_candidate=True)
    r.expect(r.git('stash list --format=%gs') == b'On main: A\nOn peer: B', 'lost stash entry')
    r.expect((r.root / 'one').read_text() == 'one\n' and (r.base / 'peer/two').read_text() == 'two\n',
             'stashed change stayed in a worktree')


@case('switch-worktree-removed-table', True)
def switch_worktree_removed(r):
    r.git('branch side ' + r.a)
    r.git('worktree add -q -b peer ../peer')
    r.overlap('switch -q side', 'open worktrees/peer/reftable/tables.list', 'worktree remove ../peer',
              pause_candidate=True)
    r.expect(r.git('symbolic-ref HEAD') == b'refs/heads/side', 'did not switch')


@case('stash-last')
@case('stash-last-table', True)
@case('stash')
@case('stash-table', True)
def stash(r):
    for text in (['b'] if 'last' in r.name else ['a', 'b']):
        (r.root / 'one').write_text(text)
        r.git('stash push -qm ' + text)
    (r.root / 'two').write_text('third')
    tip = []
    gate = 'tables.list.lock' if (r.dot / 'reftable').exists() else 'refs/stash.lock'
    r.overlap('stash drop -q', 'create ' + gate, 'stash push -qm third', pause_candidate=True,
              receipt=lambda: tip.append(r.oid('refs/stash')), success=(None, True))
    actual = r.run('rev-parse --verify refs/stash').stdout.strip()
    r.expect(tip and actual == tip[0].encode() and actual in r.git('stash list --format=%H'),
             f'LOST stash receipt {tip}')


@case('log-cut')
@case('log-cut-table', True)
def log_cut(r):
    c = r.commit('three')
    r.git('branch x ' + r.a)
    r.git('update-ref -m second refs/heads/x ' + r.b)
    gate = 'tables.list.lock' if (r.dot / 'reftable').exists() else 'refs/heads/x.lock'
    r.overlap('reflog delete --rewrite --updateref refs/heads/x@{0}', 'create ' + gate,
              'update-ref -m third refs/heads/x ' + c, pause_candidate=True, success=(None, True))
    r.expect(r.oid('x') == c and c.encode() in r.git('reflog show --format=%H x'), 'LOST log receipt ' + c)


@case('log-lock')
def log_lock(r):
    r.overlap('reflog expire --expire=all refs/heads/main', 'rename logs/refs/heads/main',
              'update-ref refs/heads/main ' + r.a, held=['refs/heads/main.lock', 'logs/refs/heads/main.lock'],
              success=(True, False))


@case('cas')
@case('cas-table', True)
def cas(r):
    c = r.commit('three')
    r.git('branch x ' + r.a)
    gate = 'tables.list.lock' if (r.dot / 'reftable').exists() else 'refs/heads/x.lock'
    r.overlap(f'update-ref refs/heads/x {r.b} {r.a}', 'create ' + gate,
              f'update-ref refs/heads/x {c} {r.a}', pause_candidate=True, success=(False, True))
    r.expect(r.oid('x') == c, 'LOST concurrent CAS ' + c)


@case('pack-refs')
def pack_refs(r):
    r.git('branch x ' + r.a)
    r.overlap('pack-refs --all', 'rename packed-refs', 'update-ref refs/heads/x ' + r.b,
              pause_candidate=True, held=['packed-refs.lock'])
    r.expect(r.oid('x') == r.b, 'LOST loose override')


@case('delete-packed')
def delete_packed(r):
    r.git('branch x ' + r.a)
    r.git('pack-refs --all')
    r.overlap('update-ref -d refs/heads/x', 'rename packed-refs', 'pack-refs --all',
              held=['refs/heads/x.lock', 'packed-refs.lock'], success=(True, False))


@case('delete-order')
def delete_order(r):
    r.git('branch x ' + r.a)
    r.git('pack-refs --all')
    r.overlap('update-ref -d refs/heads/x', 'create packed-refs.lock', 'update-ref refs/heads/x ' + r.b,
              pause_candidate=True, held=['refs/heads/x.lock'], success=(True, False))


@case('table-lock', True)
def table_lock(r):
    r.overlap('branch x', 'rename tables.list', 'branch y', held=['reftable/tables.list.lock'],
              success=(True, False))


@case('table-order', True)
def table_order(r):
    r.git('worktree add -b linked ../linked')
    c = r.commit('third')
    cmd = '-C ../linked update-ref HEAD '
    r.overlap(cmd + r.a, 'after-create tables.list.lock', cmd + c, pause_candidate=True, success=(True, False))
    stacks = [p for p in r.at_gate if p.endswith('tables.list.lock')]
    check(len(stacks) == 1, stacks)
    r.detail.append('private-first' if stacks[0].startswith('worktrees/') else 'shared-first')
    r.extra['linked'] = r.snapshot(r.base / 'linked')
    r.expect(r.oid('refs/heads/linked') == r.a, 'linked HEAD update vanished')


@case('table-compact', True)
def table_compact(r):
    r.git('config reftable.autoCompact false')
    for name in ['x', 'y', 'z']:
        r.git('branch ' + name)
    r.overlap('pack-refs --all', 'after-unlink tables.list.lock', 'branch appended', pause_candidate=True)
    r.expect(any(f.endswith('.ref.lock') for f in r.at_gate), 'no compaction input locked')
    r.expect(r.oid('appended') == r.b, 'LOST append during compaction')
    for layer in (r.dot / 'reftable/tables.list').read_text().splitlines():
        r.expect((r.dot / 'reftable' / layer).exists(), 'missing live table')


@case('compact-retire-adopted', True)
@case('compact-retire-saved', True)
@case('compact-retire-guard', True)
@case('compact-retire-input', True)
def compact_retire(r):
    r.git('config reftable.autoCompact false')
    for name in ['x', 'y', 'z']:
        r.git('branch ' + name)
    tables = r.dot / 'reftable'
    listing = (tables / 'tables.list').read_bytes()
    inputs = [tables / name for name in listing.decode().splitlines()]
    kept = {}

    def peer():
        if r.exe == GIT:
            return
        if r.name.endswith('-adopted'):
            (tables / 'tables.list').write_bytes(listing)
        elif r.name.endswith('-saved'):
            (tables / 'tables.list.prev').write_bytes(listing)
        else:
            for table in inputs:
                path = table if r.name.endswith('-input') else table.with_name(table.name + '.lock')
                tmp = r.base / 'replacement'
                tmp.write_bytes(path.read_bytes())
                tmp.replace(path)
        kept.update((table, table.stat().st_ino) for table in inputs)

    r.overlap('pack-refs --all', 'after-rename tables.list', 'rev-parse HEAD', pause_candidate=True,
              receipt=peer, success=(True, True))
    check(all(table.exists() and table.stat().st_ino == ino for table, ino in kept.items()),
          'removed a table that was no longer ours to remove')
    for path in [*tables.glob('*.ref.lock'), tables / 'tables.list.prev']:
        path.unlink(missing_ok=True)


@case('stash-last-retaken')
def stash_retaken(r):
    (r.root / 'one').write_text('changed')
    r.git('stash push -qm one')
    r.git('pack-refs --all')
    tip = r.oid('refs/stash')
    (r.dot / 'refs/stash').write_text(tip + '\n')
    lock = r.dot / 'refs/stash.lock'

    def peer():
        if r.exe != GIT:
            lock.unlink()
            lock.write_bytes(b'peer')

    r.overlap('stash drop -q', 'after-rename packed-refs', 'rev-parse HEAD', pause_candidate=True,
              receipt=peer, success=(r.exe == GIT, True))
    if r.exe != GIT:
        check(lock.read_bytes() == b'peer' and r.oid('refs/stash') == tip, 'dropped under a foreign lock')
        lock.unlink()
        r.run('stash drop -q').check_returncode()


@case('rewrite-backup-edited')
def rewrite_backup(r):
    r.git('branch x')
    r.env = dict(r.env, FILTER_BRANCH_SQUELCH_WARNING='1')
    old = r.oid('x')
    backup = r.dot / 'refs/original/refs/heads/x'

    def peer():
        if r.exe != GIT:
            backup.write_text('0' * len(old) + '\n')

    cmd = ['filter-branch', '-f', '--msg-filter', 'echo rewritten', 'x']
    # Git's filter-branch is a shell script, which the trace cannot follow.
    if r.exe != GIT:
        r.overlap(cmd, 'after-link refs/original/refs/heads/x', 'rev-parse HEAD', pause_candidate=True,
                  receipt=peer, success=(False, True))
        check(r.oid('x') == old, 'published past an edited backup')
        backup.unlink(missing_ok=True)
    r.run(cmd, exe=r.exe).check_returncode()


@case('collector-settings')
def collector_settings(r):
    oid = r.git('hash-object -w --stdin', b'unpacked').decode()
    r.git('pack-objects .git/objects/pack/pack', (oid + '\n').encode())
    loose = r.dot / 'objects' / oid[:2] / oid[2:]
    os.utime(loose, (1000000000, 1000000000))
    for cmd in ('prune', 'prune-packed', '-c gc.auto=1 gc --auto'):
        p = r.run('-c core.commitgraph=bogus ' + cmd, exe=r.exe)
        check(p.returncode == 128 and loose.exists(), (cmd, 'ran with an invalid setting', p.returncode))


@case('prune-boundary-moved')
@case('prune-candidate-moved')
def prune_moved(r):
    (r.dot / 'shallow').write_bytes((r.oid('HEAD') + '\n').encode())
    oids = sorted(r.git('hash-object -w --stdin', text).decode() for text in (b'one', b'two'))
    first, second = (r.dot / 'objects' / oid[:2] / oid[2:] for oid in oids)
    order = r.git('prune -n --expire=now').decode().split()
    if order.index(oids[0]) > order.index(oids[1]):
        first, second = second, first
    content = second.read_bytes()

    def peer():
        if r.exe == GIT:
            return
        if r.name == 'prune-boundary-moved':
            with (r.dot / 'shallow').open('ab') as file:
                file.write((r.oid('HEAD') + '\n').encode())
        else:
            os.utime(second, (1100000000, 1100000000))

    # A moved shallow boundary changes what is reachable; a touched candidate only leaves the candidates.
    r.overlap('prune --expire=now', 'after-unlink ' + first.name, 'rev-parse HEAD',
              pause_candidate=True, receipt=peer, success=(r.exe == GIT or r.name == 'prune-candidate-moved', True))
    if r.exe != GIT:
        check(second.read_bytes() == content, 'pruned after its basis changed')
        r.run('prune --expire=now', exe=r.exe).check_returncode()


@case('midx-link-replaced')
@case('midx-retire-replaced')
@case('midx-pack-replaced')
def midx_replaced(r):
    r.git('repack -adn')
    write = 'multi-pack-index write --bitmap'
    directory = r.packs / 'multi-pack-index.d'
    flat = r.packs / 'multi-pack-index'
    link, retire = r.name == 'midx-link-replaced', r.name == 'midx-retire-replaced'
    if link or retire:
        r.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
        r.git(write + (' --incremental' if retire else ''))
        del r.env['GIT_TEST_MIDX_WRITE_REV']
        r.commit('third')
        r.git('repack -dn')
    receipts = {}

    def peer():
        if r.exe == GIT:
            return
        if link:
            paths = list(directory.glob('*.bitmap'))
        elif retire:
            paths = list(directory.glob('*.midx'))
        else:
            paths = list(r.packs.glob('*.pack'))
        check(paths, 'nothing to replace')
        for path in paths:
            tmp = r.base / 'replacement'
            tmp.write_bytes(path.read_bytes())
            tmp.replace(path)
            receipts[path] = path.stat().st_ino

    cmd = write + (' --incremental' if link else '')
    if retire:
        # The chain is the entry point, and goes first.
        point = 'after-unlink multi-pack-index-chain'
    elif r.exe == GIT:
        point = 'rename multi-pack-index-chain' if link else 'rename multi-pack-index'
    else:
        point = 'after-link bitmap'
    if link and r.exe != GIT:
        # The base is linked first; replace it once the new layer file is linked too.
        r.overlap(cmd, 'after-link midx', 'rev-parse HEAD', pause_candidate=True, next_gate=('midx', peer),
                  success=(False, True))
    else:
        r.overlap(cmd, point, 'rev-parse HEAD', pause_candidate=True, receipt=peer, success=(r.exe == GIT, True))
    if r.exe != GIT:
        check(all(p.exists() and p.stat().st_ino == ino for p, ino in receipts.items()), 'removed a peer file')
        if link:
            check(flat.exists() and not (directory / 'multi-pack-index-chain').exists(), 'published over a replaced link')
        elif not retire:
            check(not flat.exists(), 'published an index of a replaced pack')


@case('rename-log-retaken')
def rename_log(r):
    r.git('branch side')
    log = r.dot / 'logs/refs/heads/next'
    receipts = []

    def peer():
        if r.exe != GIT:
            tmp = r.base / 'replacement'
            tmp.write_bytes(log.read_bytes())
            tmp.replace(log)
            receipts.append(log.stat().st_ino)

    point = 'rename logs/refs/heads/next' if r.exe == GIT else 'after-rename logs/refs/heads/next'
    r.overlap('branch -m side next', point, 'rev-parse HEAD', pause_candidate=True, receipt=peer,
              success=(r.exe == GIT, True))
    if r.exe != GIT:
        check(r.oid('side') == r.b and log.stat().st_ino == receipts[0], 'renamed over a replaced log')
        log.unlink()
        r.run('branch -m side next', exe=r.exe).check_returncode()


@case('head-lock-retaken')
def head_lock(r):
    lock = r.dot / 'HEAD.lock'

    def peer():
        if r.exe != GIT:
            lock.unlink()
            lock.write_bytes(b'peer')

    r.git('branch first ' + r.a)
    history = (r.dot / 'logs/HEAD').read_bytes()
    # The HEAD log row is written after an earlier reference of the transaction is published.
    stdin = f'update refs/heads/first {r.b}\nupdate refs/heads/main {r.a}\n'.encode()
    r.overlap('update-ref --stdin', 'after-rename refs/heads/first', 'rev-parse --git-dir', pause_candidate=True,
              stdin=stdin, receipt=peer, success=(r.exe == GIT, True))
    if r.exe != GIT:
        check(lock.read_bytes() == b'peer', 'removed a foreign lock')
        check((r.dot / 'logs/HEAD').read_bytes() == history, 'wrote a log under a foreign lock')
        lock.unlink()
        # Only the reference under the lock was published: there is no run of Git to compare with.
        r.refusal = r.snapshot()


@case('paired-rollback-adopted', True)
@case('paired-rollback-lock', True)
@case('paired-rollback-table', True)
def paired_rollback(r):
    r.git('worktree add -q -b linked ../linked')
    linked = str(r.root.parent / 'linked')
    stacks = [r.dot / 'reftable', r.dot / 'worktrees/linked/reftable']
    known = {table for stack in stacks for table in stack.glob('*.ref')}
    kept, locks = {}, []

    def peer():
        path, = r.dot.rglob('tables.list.prev')
        staged = [table for stack in stacks for table in stack.glob('*.ref') if table not in known]
        check(staged, 'no staged table')
        for table in staged:
            listing = table.parent / 'tables.list'
            tmp = r.base / 'replacement'
            if r.name.endswith('-adopted'):
                tmp.write_bytes(listing.read_bytes() + table.name.encode() + b'\n')
                tmp.replace(listing)
            elif r.name.endswith('-lock'):
                lock = table.parent / 'tables.list.lock'
                if lock.exists():
                    tmp.write_bytes(lock.read_bytes())
                    tmp.replace(lock)
                    locks.append(lock)
            else:
                tmp.write_bytes(table.read_bytes())
                tmp.replace(table)
            kept[table] = table.stat().st_ino
        # Fail the publication, so that the staged tables are rolled back.
        tmp.write_bytes(path.read_bytes())
        tmp.replace(path)
        locks.append(path)

    cmd = ['-C', linked, 'update-ref', 'HEAD', r.a]
    if r.exe == GIT:
        r.run(cmd).check_returncode()
        return
    r.overlap(cmd, 'after-link tables.list.prev', 'rev-parse HEAD', pause_candidate=True, receipt=peer,
              success=(False, True))
    held = [table for table in kept if r.name != 'paired-rollback-lock' or (table.parent / 'tables.list.lock').exists()]
    check(all(table.exists() and table.stat().st_ino == kept[table] for table in held), 'removed a table not ours')
    for path in locks:
        path.unlink(missing_ok=True)
    if r.name.endswith('-adopted'):
        for table in kept:
            listing = table.parent / 'tables.list'
            listing.write_text(listing.read_text().replace(table.name + '\n', ''))
    r.run(cmd, exe=r.exe).check_returncode()


@case('compact-overlapping-base', True)
def overlapping_base(r):
    r.env['GIT_TEST_REFTABLE_AUTOCOMPACTION'] = '0'
    r.git('pack-refs --all')
    r.git('branch x')
    r.git('branch y')
    r.git('update-ref --stdin', b''.join(b'create refs/tags/t%d HEAD\n' % i for i in range(2000)))
    tables = r.dot / 'reftable'
    original = (tables / 'tables.list').read_bytes()
    names = original.splitlines(True)
    # Only a damaged list places the newest table below older ones.
    damaged = b''.join(names[-1:] + names[1:-1])
    (tables / 'tables.list').write_bytes(damaged)
    if r.exe != GIT:
        p = r.run('pack-refs --auto', exe=r.exe)
        check(p.returncode and (tables / 'tables.list').read_bytes() == damaged, ('merged a damaged stack', p.returncode))
    (tables / 'tables.list').write_bytes(original)


@case('gc-roots-moved')
def gc_roots(r):
    r.env['GIT_COMMITTER_DATE'] = '1000000000 +0000'
    r.git('branch old')
    r.env['GIT_COMMITTER_DATE'] = '1750000000 +0000'
    logs = r.dot / 'logs/refs/heads/old'
    before = logs.read_bytes()

    def peer():
        if r.exe != GIT:
            (r.dot / 'shallow').write_bytes((r.oid('HEAD') + '\n').encode())
            r.refusal = r.snapshot()

    r.overlap('gc --quiet', 'after-rename packed-refs', 'rev-parse HEAD', pause_candidate=True, receipt=peer,
              success=(r.exe == GIT, True))
    if r.exe != GIT:
        check(logs.read_bytes() == before, 'expired reflogs although the roots changed')
        (r.dot / 'shallow').unlink()


@case('prune-directory-retaken')
def prune_directory(r):
    stale = r.dot / 'objects/tmp_objdir-stale'
    stale.mkdir()
    (stale / 'only').write_bytes(b'x')
    for path in (stale / 'only', stale):
        os.utime(path, (1000000000, 1000000000))
    receipts = []

    def peer():
        if r.exe != GIT:
            claimed, = [p for p in (r.dot / 'objects').rglob('*') if p.is_dir() and '.fori-' in p.name
                        and not list(p.iterdir())]
            claimed.rename(r.base / 'moved')
            claimed.mkdir()
            receipts.append((claimed, claimed.stat().st_ino))

    r.overlap('prune --expire=1.day.ago', 'after-unlink only', 'rev-parse HEAD', pause_candidate=True, receipt=peer,
              success=(r.exe == GIT, True))
    for claimed, inode in receipts:
        found = [p for p in (r.dot / 'objects').rglob('*') if p.is_dir() and p.stat().st_ino == inode]
        check(found, 'removed a replacement directory')
        found[0].rmdir()


@case('tip-cleanup-chain')
def tip_cleanup(r):
    for rev in (b'HEAD^\n', b'HEAD\n^HEAD^\n'):
        r.git('pack-objects --revs .git/objects/pack/pack', rev)
    r.git('prune-packed')
    r.git('multi-pack-index write --incremental')
    directory = r.packs / 'multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    old, = directory.glob('*.midx')

    def peer():
        tmp = r.base / 'replacement'
        tmp.write_bytes(chain.read_bytes())
        tmp.replace(chain)

    r.overlap('-c repack.midxNewLayerThreshold=2 repack -dn --geometric=2 --write-midx=incremental',
              'after-unlink .pack', 'rev-parse HEAD', pause_candidate=True, receipt=peer, success=(True, True))
    check(old.exists() or r.exe == GIT, 'retired a layer under another chain')
    r.git('multi-pack-index verify')


@case('paired-previous-retaken', True)
def paired_previous(r):
    r.git('worktree add -q -b linked ../linked')
    linked = str(r.root.parent / 'linked')
    receipts = []

    def peer():
        if r.exe != GIT:
            path, = r.dot.rglob('tables.list.prev')
            tmp = r.base / 'replacement'
            tmp.write_bytes(path.read_bytes())
            tmp.replace(path)
            receipts.append(path)
            r.refusal = r.snapshot()

    cmd = ['-C', linked, 'update-ref', 'HEAD', r.a]
    if r.exe == GIT:
        r.run(cmd).check_returncode()
        return
    r.overlap(cmd, 'after-link tables.list.prev', 'rev-parse HEAD', pause_candidate=True, receipt=peer,
              success=(False, True))
    check(r.git(['-C', linked, 'rev-parse', 'HEAD']) == r.b.encode(), 'published over a replaced list backup')
    for path in receipts:
        check(path.exists(), 'removed a peer file')
        path.unlink()


@case('nested-log-retaken')
def nested_log(r):
    r.git('branch side')
    log = r.dot / 'logs/refs/heads/side/x'
    receipts = []

    def peer():
        tmp = r.base / 'replacement'
        tmp.write_bytes(log.read_bytes())
        tmp.replace(log)
        receipts.append(log.stat().st_ino)

    if r.exe == GIT:
        r.run('branch -m side side/x').check_returncode()
        return
    history = r.git('reflog show --format=%H:%gs side')
    r.overlap('branch -m side side/x', 'after-link logs/refs/heads/side/x', 'rev-parse HEAD', pause_candidate=True,
              receipt=peer, success=(False, True))
    check(r.oid('side') == r.b, 'lost the source branch')
    # The peer's log blocks the restore, so the source log stays under the name Git uses for a rename.
    saved = r.dot / 'logs/refs/.tmp-renamed-log'
    check(b'branch: Created' in saved.read_bytes(), 'lost the source reflog')
    log.unlink()
    log.parent.rmdir()
    saved.rename(log.parent)
    check(r.git('reflog show --format=%H:%gs side') == history, 'source reflog changed')
    r.run('branch -m side side/x', exe=r.exe).check_returncode()


@case('symbolic-ref-link')
def symbolic_link(r):
    r.git('branch x')
    p = r.run('-c core.preferSymlinkRefs=true symbolic-ref HEAD refs/heads/x', exe=r.exe)
    p.check_returncode()
    check((r.dot / 'HEAD').is_symlink(), 'wrote a regular file for a symbolic link')


@case('separate-git-dir-itself')
def separate_itself(r):
    moved = str(r.root.parent / 'moved.git')
    r.run(['init', '-q', '--separate-git-dir=' + moved], exe=r.exe).check_returncode()
    r.run(['init', '-q', '--separate-git-dir=' + moved], exe=r.exe).check_returncode()
    r.dot = Path(moved)
    r.packs = r.dot / 'objects/pack'


@case('probe-replaced')
def probe_replaced(r):
    if sys.platform != 'darwin' or r.exe == GIT:
        return
    made = r.base / 'made'
    probe = made / '.git' / '\u00e4'

    def peer():
        tmp = r.base / 'replacement'
        tmp.write_bytes(b'peer')
        tmp.replace(probe)

    r.overlap(['init', '-q', made], 'after-create \u00e4', 'rev-parse HEAD', pause_candidate=True, receipt=peer,
              success=(False, True))
    check(probe.read_bytes() == b'peer', 'removed a peer file')


@case('rename-shadow-lock')
@case('rename-shadow-packed')
def rename_shadow(r):
    r.git('branch dest ' + r.a)
    r.git('pack-refs --all')
    r.git('branch side')
    lock = r.dot / 'refs/heads/dest.lock'
    packed = r.dot / 'packed-refs'
    path = lock if r.name.endswith('-lock') else packed
    receipts = []

    def peer():
        tmp = r.base / 'replacement'
        tmp.write_bytes(path.read_bytes())
        tmp.replace(path)
        receipts.append((path.stat().st_ino, packed.read_bytes()))

    if r.exe == GIT:
        r.run('branch -M side dest').check_returncode()
        return
    # The second packed draft is the one which drops the entry the renamed branch shadows.
    r.env['OV_NTH'] = '2'
    r.overlap('branch -M side dest', 'after-create packed-refs.new', 'rev-parse HEAD', pause_candidate=True,
              receipt=peer, success=(False, True))
    check(packed.read_bytes() == receipts[0][1], 'rewrote packed refs under a changed generation')
    check(path != lock or lock.stat().st_ino == receipts[0][0], 'removed a foreign lock')
    lock.unlink(missing_ok=True)
    r.refusal = r.snapshot()


@case('repack-damaged-ages')
def damaged_ages(r):
    r.git('hash-object -w --stdin', b'unreachable')
    r.git('repack -adq --cruft')
    times, = r.packs.glob('*.mtimes')
    original = times.read_bytes()
    times.chmod(0o644)
    times.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
    r.commit('loose')
    before = sorted((p.name, p.stat().st_ino) for p in r.packs.iterdir())
    if r.exe != GIT:
        p = r.run('repack --geometric=2 -d -q', exe=r.exe)
        check(p.returncode and sorted((q.name, q.stat().st_ino) for q in r.packs.iterdir()) == before,
              ('grouped packs around unreadable ages', p.returncode))
    times.write_bytes(original)


@case('head')
def head(r):
    r.git('branch x')
    r.overlap('update-ref HEAD ' + r.a, 'rename refs/heads/main', 'symbolic-ref HEAD refs/heads/x',
              held=['HEAD.lock', 'refs/heads/main.lock'], success=(True, False))


@case('pseudo')
def pseudo(r):
    r.overlap('update-ref ORIG_HEAD ' + r.a, 'rename ORIG_HEAD', 'update-ref ORIG_HEAD ' + r.b,
              held=['ORIG_HEAD.lock'], success=(True, False))
    r.extra['orig'] = r.oid('ORIG_HEAD')


@case('index')
@case('split')
def index_lock(r):
    if r.name == 'split':
        r.git('update-index --split-index')
    (r.root / 'one').write_text('outer')
    (r.root / 'two').write_text('inner')
    r.overlap('add one', 'rename /index', 'add two', held=['index.lock'], success=(True, False))
    if r.name == 'split':
        shared = r.git('rev-parse --shared-index-path').decode()
        r.expect(shared and (r.root / shared).is_file(), 'shared base removed')


@case('index-before')
def index_before(r):
    (r.root / 'one').write_text('outer')
    (r.root / 'two').write_text('inner')
    tip = r.git('hash-object two')
    peer = []
    rc, _ = r.overlap('add one', 'create index.lock', 'add two', pause_candidate=True,
                      receipt=lambda: peer.append(r.snapshot()), success=(None, True))
    if rc:
        r.refusal = peer[0]
    r.expect(r.oid(':two').encode() == tip, 'LOST staged two')


@case('split-before')
def split_before(r):
    (r.root / 'one').write_text('changed')
    peer = []
    rc, _ = r.overlap('add one', 'create index.lock', 'update-index --split-index', pause_candidate=True,
                      receipt=lambda: peer.append(r.snapshot()), success=(None, True))
    if rc:
        r.refusal = peer[0]
    shared = r.git('rev-parse --shared-index-path').decode()
    r.expect(shared and (r.root / shared).is_file(), 'stale full index replaced split image')


@case('config')
@case('config-before')
def config(r):
    before = r.name == 'config-before'
    r.overlap('config overlap.x first', 'create config.lock' if before else 'rename /config',
              'config overlap.y second', pause_candidate=before, held=[] if before else ['config.lock'],
              success=(True, before))
    r.extra['config'] = r.git('config --get-regexp ^overlap')


@case('gc')
@case('gc-lock')
@case('maintenance')
def gc(r):
    task = r.name == 'maintenance'
    cmd = 'maintenance run --task=pack-refs' if task else 'gc --quiet'
    path = 'objects/maintenance.lock' if task else 'gc.pid.lock' if r.name == 'gc-lock' else 'gc.pid'
    point = 'after-rename ' if path == 'gc.pid' else 'after-create '
    r.overlap(cmd, point + path, cmd, held=[path], success=(True, task),
              receipt=lambda: r.expect(not (r.dot / 'packed-refs').exists(), 'peer ran despite maintenance lock'))
    r.expect(not (r.dot / path).exists(), 'owner did not release ' + path)


@case('graph')
@case('chain')
@case('graph-switch')
@case('graph-before')
def graph(r):
    cmd = 'commit-graph write --reachable'
    split = cmd + ' --split=no-merge'
    if r.name in ('chain', 'graph-switch'):
        r.git(split)
        r.commit('three')
    if r.name == 'graph-switch':
        r.overlap(cmd, 'rename objects/info/commit-graph', split, held=['objects/info/commit-graph.lock'])
    elif r.name == 'graph-before':
        r.overlap(split, 'create commit-graph-chain.lock', cmd, pause_candidate=True, success=(None, True))
    else:
        chain = r.name != 'graph'
        path = 'objects/info/' + ('commit-graphs/commit-graph-chain' if chain else 'commit-graph')
        writer = split if chain else cmd
        r.overlap(writer, 'rename ' + path, writer, held=[path + '.lock'], success=(True, False))
    chainfile = r.dot / 'objects/info/commit-graphs/commit-graph-chain'
    if chainfile.exists():
        for oid in chainfile.read_text().splitlines():
            r.expect(chainfile.with_name('graph-' + oid + '.graph').is_file(), 'dangling graph layer')


@case('midx')
@case('midx-chain')
@case('midx-before')
def midx(r):
    r.git('repack -ad')
    cmd = 'multi-pack-index write'
    if r.name == 'midx-chain':
        r.git(cmd + ' --incremental')
        r.commit('three')
        r.git('repack -d')
        r.overlap(cmd + ' --incremental', 'rename multi-pack-index-chain', cmd,
                  held=['objects/pack/multi-pack-index.d/multi-pack-index-chain.lock'], success=(True, None))
    elif r.name == 'midx-before':
        r.overlap(cmd, 'create multi-pack-index.lock', cmd + ' --bitmap', pause_candidate=True, success=(None, True))
    else:
        r.overlap(cmd, 'rename multi-pack-index', cmd, held=['objects/pack/multi-pack-index.lock'], success=(True, False))


@case('midx-short-peer')
def midx_short_peer(r):
    r.git('repack -adn')
    original, = r.packs.glob('*.pack')
    alias = r.packs / 'pack-short.pack'
    index = alias.with_suffix('.idx')
    for ext in ('.pack', '.idx'):
        shutil.copyfile(original.with_suffix(ext), alias.with_suffix(ext))
    peer = r.packs / 'new-index'
    shutil.copyfile(index, peer)
    inode = peer.stat().st_ino

    def replace():
        os.replace(peer, index)

    cmd = 'multi-pack-index write --stdin-packs'
    status, _ = r.overlap(cmd, 'create multi-pack-index.lock', 'rev-parse HEAD',
                          pause_candidate=True, receipt=replace, stdin=b'pack-short.idx\n',
                          success=(r.exe == GIT, True))
    check(index.stat().st_ino == inode, 'lost replacement index')
    if r.exe != GIT:
        check(status == 128 and not (r.packs / 'multi-pack-index').exists(), 'published from stale alias')
    check(not (r.packs / 'multi-pack-index.lock').exists(), 'leaked index lock')


@case('midx-flatten')
@case('midx-split')
def midx_conversion(r):
    r.git('repack -ad')
    split = r.name == 'midx-split'
    write = 'multi-pack-index write'
    r.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
    r.git(write + ' --bitmap' + ('' if split else ' --incremental'))
    del r.env['GIT_TEST_MIDX_WRITE_REV']
    r.commit('three')
    r.git('repack -d')
    flat = 'objects/pack/multi-pack-index'
    chain = flat + '.d/multi-pack-index-chain'
    source, dest = (flat, chain) if split else (chain, flat)
    cmd = write + (' --incremental --bitmap' if split else '')
    r.overlap(cmd, 'rename ' + dest, cmd, pause_candidate=True, held=[dest+'.lock'], success=(True, False))
    r.expect(not (r.dot/source).exists() and (r.dot/dest).is_file(), 'incomplete MIDX conversion')
    r.git('multi-pack-index verify')
    if split:
        r.git('rev-list --test-bitmap HEAD')
        r.expect(not list(r.packs.glob('multi-pack-index-*')), 'old flat sidecar retained')
    else:
        r.expect(not list((r.packs/'multi-pack-index.d').iterdir()), 'old layer retained')


@case('geometric-named')
def geometric_named(r):
    # Two equal packs would roll up if the named exclusion were ignored.
    for rev in (b'HEAD^\n', b'HEAD\n^HEAD^\n'):
        r.git('pack-objects --revs .git/objects/pack/pack', rev)
    r.git('prune-packed')
    before = {p: p.stat().st_ino for p in r.packs.glob('*.pack')}
    check(len(before) == 2, 'expected two packs')
    name = min(before).name
    r.overlap('repack --geometric=2 -dm --keep-pack=' + name, 'rename multi-pack-index',
              'branch peer HEAD', pause_candidate=True, held=['objects/pack/multi-pack-index.lock'])
    check(before == {p: p.stat().st_ino for p in r.packs.glob('*.pack')}, 'changed retained packs')
    r.git('multi-pack-index verify')
    check(r.oid('peer') == r.oid(), 'lost concurrent reference')


@case('tip-absorb')
@case('tip-survivor')
@case('tip-bitmap')
@case('tip-cleanup')
def tip_compact(r):
    r.git('repack -ad')
    base, = r.packs.glob('*.pack')
    write = 'multi-pack-index write --incremental --bitmap'
    r.git(write)
    chain = r.packs / 'multi-pack-index.d/multi-pack-index-chain'
    keep = None
    for name in ('three', 'four', 'five'):
        r.commit(name)
        checksum = r.git('pack-objects --revs .git/objects/pack/pack', b'HEAD\n^HEAD^\n').decode()
        if name == 'three':
            keep = r.packs / f'pack-{checksum}.pack'
            keep.with_suffix('.keep').touch()
    r.git('prune-packed')
    r.git('multi-pack-index write --incremental')
    layers = chain.read_text().splitlines()
    check(len(layers) == 2, 'expected two layers')
    tip = chain.with_name('multi-pack-index-' + layers[-1] + '.midx')
    before = {p: p.stat().st_ino for p in r.packs.glob('*.pack')}
    cmd = '-c repack.midxNewLayerThreshold=2 repack -dn --geometric=2 --write-midx=incremental --write-bitmap-index'
    conflict = r.name != 'tip-absorb' and r.exe != GIT
    receipts = {}

    def peer():
        current, = chain.read_text().splitlines()
        check(current not in layers, 'did not absorb base')
        r.git('multi-pack-index verify')
        r.git('rev-list --test-bitmap HEAD')
        if not conflict:
            return
        path = {'tip-survivor': keep.with_suffix('.idx'), 'tip-cleanup': tip,
                'tip-bitmap': chain.with_name('multi-pack-index-' + current + '.bitmap')}[r.name]
        tmp = r.base / 'replacement'
        shutil.copyfile(path, tmp)
        tmp.replace(path)
        receipts[path] = path.stat().st_ino

    r.overlap(cmd, 'after-rename multi-pack-index-chain', 'branch peer HEAD', pause_candidate=True,
              receipt=peer, success=(not conflict, True))
    for path in (base, keep):
        check(path.stat().st_ino == before[path], 'changed surviving pack')
    if conflict:
        check(all(p.exists() for p in before), 'retired inputs despite changed publication')
        check(all(p.stat().st_ino == ino for p, ino in receipts.items()), 'lost peer replacement')
    elif r.exe != GIT:
        check(not tip.exists() and len(list(r.packs.glob('*.pack'))) == 3, 'stale bare tip or old packs')
    r.git('rev-list --test-bitmap HEAD')


@case('layer-external-append')
@case('layer-external-convert')
@case('layer-external-compact')
@case('layer-append-written-reverse')
@case('layer-append-reverse')
@case('layer-append-source')
@case('layer-append-index')
@case('layer-append-bitmap')
@case('layer-detached-index')
@case('layer-detached-pack')
@case('layer-split-reverse')
@case('layer-split-base')
@case('layer-split-tip')
def layer_publication(r):
    external = r.name.startswith('layer-external-')
    split = r.name.startswith('layer-split-') or r.name == 'layer-external-convert'
    detached = r.name.startswith('layer-detached-')
    r.git('repack -adn')
    write = 'multi-pack-index write --bitmap'
    if external:
        r.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
    r.git(write if split else write + ' --incremental')
    if external:
        from upkeep_storage import external_bitmap_base
        del r.env['GIT_TEST_MIDX_WRITE_REV']
        reverse = external_bitmap_base(r.packs, split)
        r.git('rev-list --test-bitmap HEAD')
    flat = r.packs / 'multi-pack-index'
    directory = r.packs / 'multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    entry = flat if split else chain
    before = (entry.stat().st_ino, entry.read_bytes())
    original = set(directory.glob('*.midx'))
    first, = r.packs.glob('*.idx')
    r.commit('third')
    r.git('repack -dn')
    cmd = write + ' --incremental' + (' --no-write-chain-file' if detached else '')
    if r.name == 'layer-external-compact':
        r.git(cmd)
        before = (entry.stat().st_ino, entry.read_bytes())
        cmd = 'multi-pack-index compact --bitmap --incremental ' + ' '.join(chain.read_text().splitlines())
    if r.name == 'layer-append-written-reverse':
        r.env['GIT_TEST_MIDX_WRITE_REV'] = '1'
    control = r.exe == GIT
    receipts = {}

    def peer():
        if control:
            r.git('multi-pack-index verify')
            return
        if external:
            # Conversion links the base bitmap before moving its reverse index.
            path = reverse
        elif r.name == 'layer-split-reverse':
            base = before[1][-len(r.a)//2:].hex()
            path = directory / f'multi-pack-index-{base}.rev'
            check(not path.exists(), 'unexpected base reverse index')
        elif split:
            lower, upper = chain.read_text().splitlines()
            name = lower if r.name.endswith('-base') else upper
            path = directory / f'multi-pack-index-{name}.midx'
        elif r.name.endswith('-pack'):
            path = first
        elif r.name.endswith('-source'):
            path, = original
        else:
            path, = set(directory.glob('*.midx')) - original
            if r.name.endswith('-bitmap'):
                path = path.with_suffix('.bitmap')
            elif r.name.endswith('-reverse'):
                path = path.with_suffix('.rev')
                check(path.exists() == (r.name == 'layer-append-written-reverse'), 'wrong reverse index state')
        tmp = r.base / 'replacement'
        # Leave valid bytes at every advertised path. Unadvertised output can
        # instead be occupied by a conflicting writer before the chain commit.
        conflict = r.name == 'layer-split-reverse' or (
            not external and not split and path.parent == directory and path not in original)
        tmp.write_bytes(b'peer' if conflict else path.read_bytes())
        tmp.replace(path)
        receipts[path] = (path.stat().st_ino, path.read_bytes())

    if split and (control or not external and r.name != 'layer-split-reverse'):
        point = 'after-rename multi-pack-index-chain'
    elif control:
        point = 'rename bitmap' if detached else 'rename multi-pack-index-chain'
    else:
        point = 'after-link bitmap'
    status, _ = r.overlap(cmd, point, 'branch peer', pause_candidate=True, receipt=peer, success=(control, True))
    if not control:
        check(status == 128, ('accepted changed MIDX inputs or outputs', status, entry.exists(),
                              chain.read_bytes() if chain.exists() else None))
        check((entry.stat().st_ino, entry.read_bytes()) == before, 'lost original index')
        if r.name in ('layer-split-reverse', 'layer-external-convert'):
            check(not chain.exists(), 'advertised conflicting base reverse index')
        check(receipts and all((p.stat().st_ino, p.read_bytes()) == state for p, state in receipts.items()),
              'lost competing layer')
    r.git('multi-pack-index verify')
    r.git('rev-list --test-bitmap HEAD~1')


@case('flat-compact-collision')
@case('flat-compact-installed')
@case('flat-compact-edited')
@case('flat-compact-restored')
@case('flat-write-restored')
@case('flat-compact-sidecar')
def flat_compact_peer(r):
    r.git('repack -adn')
    write = 'multi-pack-index write --incremental --bitmap'
    r.git(write)
    r.commit('third')
    r.git('repack -dn')
    r.git(write)
    directory = r.packs / 'multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    flat = r.packs / 'multi-pack-index'
    prior = chain.read_bytes()
    lower, upper = prior.decode().splitlines()
    cmd = 'multi-pack-index compact --bitmap ' + lower + ' ' + upper
    if r.name == 'flat-write-restored':
        r.commit('fourth')
        r.git('repack -dn')
        cmd = 'multi-pack-index write'
    old = {p: (p.stat().st_ino, p.read_bytes()) for p in directory.iterdir() if p != chain}
    control = r.exe == GIT
    restored = r.name.endswith('-restored')
    point = 'after-rename multi-pack-index'
    if not control:
        if restored:
            point = 'after-unlink multi-pack-index-chain'
        elif r.name == 'flat-compact-collision':
            point = 'after-link bitmap'
        else:
            point = 'after-link multi-pack-index'
    receipt = {}

    def peer():
        if control:
            r.git('multi-pack-index verify')
            return
        check((directory / 'multi-pack-index-chain.lock').is_file(), 'chain unlocked early')
        check((r.packs / 'multi-pack-index.lock').is_file(), 'flat index unlocked early')
        if restored:
            check(not chain.exists(), 'chain still advertised')
            chain.write_bytes(prior)
            path = chain
        elif r.name == 'flat-compact-collision':
            check(not flat.exists(), 'index exposed before bitmap')
            # A complete independent flat index wins the destination.
            other = r.base / 'other'
            shutil.copytree(r.root, other, ignore=shutil.ignore_patterns('*.lock'))
            r.git(['-C', str(other), 'multi-pack-index', 'compact', lower, upper])
            shutil.copyfile(other / '.git/objects/pack/multi-pack-index', flat)
            path = flat
        elif r.name == 'flat-compact-edited':
            path = flat
            stamp = flat.stat()
            data = bytearray(flat.read_bytes())
            data[-1] ^= 1
            flat.write_bytes(data)
            os.utime(flat, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
        else:
            path = flat
            if r.name == 'flat-compact-sidecar':
                path, = r.packs.glob('multi-pack-index-*.bitmap')
            tmp = r.base / 'replace'
            shutil.copyfile(path, tmp)
            tmp.replace(path)
        receipt[path] = (path.stat().st_ino, path.read_bytes())

    status, _ = r.overlap(cmd, point, 'branch peer', pause_candidate=True, receipt=peer, success=(control, True))
    if not control:
        check(status == 128 and chain.read_bytes() == prior, 'lost chain after competing publication')
        check(receipt and all((p.stat().st_ino, p.read_bytes()) == state for p, state in receipt.items()),
              'lost peer file')
        check(all((p.stat().st_ino, p.read_bytes()) == state for p, state in old.items()), 'retired peer layer')
        if r.name == 'flat-compact-edited':
            flat.unlink()  # Verify the preserved chain without the deliberately damaged peer index.
    r.git('multi-pack-index verify')


@case('layer-inline-peer')
@case('layer-inline-detached', table=True)
def inline_peer(r):
    from upkeep_storage import bitmap_rows

    r.git('repack -adn')
    write = 'multi-pack-index write --incremental --bitmap'
    r.git(write)
    directory = r.packs / 'multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    before = chain.read_bytes()
    for i in range(4):
        r.git('commit --allow-empty -qm tied-' + str(i))
    r.git('repack -dn')
    detached = write + ' --no-write-chain-file'
    name = r.git(detached).decode()
    index = directory / f'multi-pack-index-{name}.midx'
    bitmap = index.with_suffix('.bitmap')
    data = bitmap.read_bytes()
    width = len(name) // 2
    rows, end = bitmap_rows(data, width)
    check(len(rows) == 4 and not data[7] & 16 and not any(back for _, back, _ in rows), rows)
    # Move the first absolute sample to the end of its equal-date run.
    start, second = rows[0][2], rows[1][2]
    body = data[:start] + data[second:end] + data[start:second] + data[end:-width]
    alternate = body + hashlib.new('sha1' if width == 20 else 'sha256', body).digest()
    bitmap.unlink()
    bitmap.write_bytes(alternate)
    index.unlink()
    saved = []

    def peer():
        check(chain.read_bytes() == before, 'premature chain update')
        if r.exe == GIT:
            return
        check(bitmap.read_bytes() == alternate, 'changed adopted bitmap')
        tmp = r.base / 'replacement'
        tmp.write_bytes(alternate)
        tmp.replace(bitmap)
        saved.append(bitmap.stat().st_ino)

    attach = r.name == 'layer-inline-peer'
    cmd = write if attach else detached
    point = ('rename multi-pack-index-chain' if attach else 'rename bitmap') if r.exe == GIT else 'after-link midx'
    status, _ = r.overlap(cmd, point, 'branch peer', pause_candidate=True, receipt=peer,
                          success=(r.exe == GIT, True))
    if r.exe != GIT:
        check(status == 128 and chain.read_bytes() == before, 'accepted changed inline bitmap')
        check(saved == [bitmap.stat().st_ino] and bitmap.read_bytes() == alternate, 'lost peer bitmap')
        retry = r.run(cmd, exe=r.exe)
        check(not retry.returncode and retry.stdout == (b'' if attach else (name + '\n').encode()), retry)
        check(saved == [bitmap.stat().st_ino] and bitmap.read_bytes() == alternate, 'replaced bitmap on retry')
    if not attach:
        check(chain.read_bytes() == before, 'detached writer updated chain')
        r.git(write)
    r.git('multi-pack-index verify')
    r.git('rev-list --test-bitmap HEAD')


@case('compact-suffix-index')
@case('compact-suffix-bitmap')
@case('compact-suffix-reverse', table=True)
def compact_suffix_peer(r):
    write = 'multi-pack-index write --incremental'
    r.git('repack -adn')
    r.git(write)
    for name in ('left', 'right', 'suffix', 'tip'):
        r.commit(name)
        r.git('pack-objects --all --unpacked .git/objects/pack/pack')
        r.git('prune-packed')
        r.git(write)
    directory = r.packs / 'multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    before = chain.read_bytes()
    _, left, right, suffix, tip = before.decode().splitlines()
    cmd = f'multi-pack-index compact --incremental --base=none {left} {right}'
    ext = {'compact-suffix-index': 'midx', 'compact-suffix-bitmap': 'bitmap', 'compact-suffix-reverse': 'rev'}[r.name]
    layer = tip if ext == 'rev' else suffix
    path = directory / f'multi-pack-index-{layer}.{ext}'
    receipt = []

    def peer():
        check(chain.read_bytes() == before, 'chain changed before output publication')
        r.git('multi-pack-index verify')
        if r.exe == GIT:
            return
        if ext == 'midx':
            replacement = r.base / 'replacement'
            replacement.write_bytes(path.read_bytes())
            replacement.replace(path)
        else:
            with path.open('xb') as f:
                f.write(b'peer')
        receipt.append((path.stat().st_ino, path.read_bytes()))

    point = 'rename multi-pack-index-chain' if r.exe == GIT else 'after-link midx'
    status, _ = r.overlap(cmd, point, 'branch peer', pause_candidate=True, receipt=peer,
                          success=(r.exe == GIT, True))
    if r.exe != GIT:
        check(status == 128 and chain.read_bytes() == before, 'shifted a changed suffix')
        check(receipt == [(path.stat().st_ino, path.read_bytes())], 'lost peer generation')
        if ext != 'midx':
            path.unlink()
        retry = r.run(cmd, exe=r.exe)
        check(not retry.returncode and not retry.stdout, (retry.returncode, retry.stderr))
    names = chain.read_text().splitlines()
    check(len(names) == 3 and names[1:] == [suffix, tip], 'changed suffix on retry')
    r.git('multi-pack-index verify')


@case('compact-pack-peer')
@case('compact-layer-peer')
@case('compact-output-peer')
@case('compact-omitted-peer')
@case('compact-prefix-peer')
def compact_peer(r):
    r.git('repack -adn')
    first, = r.packs.glob('*.idx')
    write = 'multi-pack-index write --incremental --bitmap'
    r.git(write)
    shorten = r.name in ('compact-prefix-peer', 'compact-omitted-peer')
    if shorten:
        oid = r.git('hash-object -w --stdin', b'omitted')
        r.git('pack-objects .git/objects/pack/pack', oid + b'\n')
        r.git('prune-packed')
        r.git(write)
    for name in (('third', 'fourth') if shorten else ('third',)):
        r.commit(name)
        r.git('repack -dn')
        r.git(write)
    directory = r.packs / 'multi-pack-index.d'
    chain = directory / 'multi-pack-index-chain'
    prior = chain.read_bytes()
    if shorten:
        base, omitted, lower, upper = prior.decode().splitlines()
    else:
        lower, upper = prior.decode().splitlines()
    cmd = 'multi-pack-index compact --incremental --bitmap ' + lower + ' ' + upper
    if shorten:
        cmd += ' --base=' + base
    old = set(directory.glob('*.bitmap'))
    receipts = {}

    def peer():
        check(chain.read_bytes() == prior, 'published before layer was ready')
        r.git('multi-pack-index verify')
        if r.exe == GIT:
            return
        if shorten:
            layer = omitted if r.name == 'compact-omitted-peer' else base
            path = directory / ('multi-pack-index-' + layer + '.midx')
        elif r.name == 'compact-pack-peer':
            path = first
        elif r.name == 'compact-layer-peer':
            path = directory / ('multi-pack-index-' + upper + '.midx')
        else:
            path, = set(directory.glob('*.bitmap')) - old
        tmp = r.base / 'replacement'
        tmp.write_bytes(b'peer' if r.name == 'compact-output-peer' else path.read_bytes())
        tmp.replace(path)
        receipts[path] = (path.stat().st_ino, path.read_bytes())

    point = 'rename multi-pack-index-chain' if r.exe == GIT else 'after-link bitmap'
    status, _ = r.overlap(cmd, point, 'branch peer', pause_candidate=True, receipt=peer,
                          success=(r.exe == GIT, True))
    if r.exe != GIT:
        check(status == 128 and chain.read_bytes() == prior, 'published past peer replacement')
        check(receipts and all((p.stat().st_ino, p.read_bytes()) == state for p, state in receipts.items()),
              'peer file lost')
    r.git('multi-pack-index verify')
    r.git('rev-list --test-bitmap HEAD')


@case('tip-alias-keep')
@case('tip-alias-base')
def tip_alias_peer(r):
    r.git('repack -ad')
    base, = r.packs.glob('*.pack')
    r.git('multi-pack-index write --incremental --bitmap')
    alias = base.with_name(base.name.replace('pack-', 'loose-'))
    for ext in ('.pack', '.idx'):
        shutil.copyfile(base.with_suffix(ext), alias.with_suffix(ext))
    for name in ('three', 'four', 'five'):
        r.commit(name)
        r.git('pack-objects --revs .git/objects/pack/pack', b'HEAD\n^HEAD^\n')
    r.git('prune-packed')
    r.git('multi-pack-index write --incremental --bitmap')
    chain = r.packs / 'multi-pack-index.d/multi-pack-index-chain'
    check(len(chain.read_bytes().splitlines()) == 2, 'expected two layers')
    old = {p: p.stat().st_ino for p in r.packs.glob('*.pack')}
    cmd = '-c repack.midxNewLayerThreshold=2 repack -dn --geometric=2 --write-midx=incremental --write-bitmap-index'
    peer = alias.with_suffix('.keep') if r.name == 'tip-alias-keep' else base.with_suffix('.idx')
    saved = []

    def protect():
        check(len(chain.read_bytes().splitlines()) == 1, 'expected absorbed base')
        r.git('multi-pack-index verify')
        r.git('rev-list --test-bitmap HEAD')
        if r.exe != GIT:
            if peer.suffix == '.keep':
                peer.write_bytes(b'peer\n')
            else:
                copy = r.base / 'new-index'
                shutil.copyfile(peer, copy)
                copy.replace(peer)
            saved.append((peer.stat().st_ino, peer.read_bytes()))

    status, _ = r.overlap(cmd, 'after-rename multi-pack-index-chain', 'branch peer', pause_candidate=True,
                          receipt=protect, success=(r.exe == GIT or peer.suffix == '.keep', True))
    check(base.stat().st_ino == old[base], 'retired the base instead of its alias')
    if r.exe == GIT:
        check(status == 0 and not alias.exists(), 'unexpected rollup control')
    else:
        check(saved == [(peer.stat().st_ino, peer.read_bytes())], 'lost peer receipt')
        check(alias.stat().st_ino == old[alias], 'retired protected alias')
        if peer.suffix == '.idx':
            check(status == 128 and all(p.stat().st_ino == ino for p, ino in old.items()),
                  'retired inputs after base replacement')
    r.git('multi-pack-index verify')


@case('tip-split-before')
@case('tip-split-after')
@case('tip-split-marker')
@case('tip-bases-before')
@case('tip-bases-after')
@case('tip-bases-middle')
@case('tip-bases-rev-before')
@case('tip-bases-rev-after')
@case('tip-bases-rev-late')
def tip_split(r):
    bases = []
    reverse = None
    chain = r.packs / 'multi-pack-index.d/multi-pack-index-chain'
    if r.name.startswith('tip-bases-'):
        for i in range(4):
            r.commit(f'base{i}')
            revs = b'HEAD\n^HEAD^\n' if i else b'HEAD\n'
            name = r.git('pack-objects --revs .git/objects/pack/pack', revs).decode()
            bases.append(r.packs / f'pack-{name}.idx')
            if i == 1 and r.name.startswith('tip-bases-rev-'):
                from upkeep_storage import external_layer_order
                r.git(f'multi-pack-index write --incremental --preferred-pack={bases[-1].name}')
                reverse = external_layer_order(chain, bases[-1])
            elif i % 2:
                r.git(f'multi-pack-index write --incremental --bitmap --preferred-pack={bases[-1].name}')
    for i in range(3):
        (r.root / 'large').write_bytes(hashlib.shake_256(bytes([i])).digest(360000))
        r.git('add large')
        r.git(f'commit -qm large{i}')
        r.git('pack-objects --revs .git/objects/pack/pack', b'HEAD\n^HEAD^\n' if i or bases else b'HEAD\n')
    r.git('prune-packed')
    r.git('multi-pack-index write --incremental --bitmap')
    prior = chain.read_bytes()
    if bases:
        check(len(prior.splitlines()) == 3, 'missing multi-pack base layers')
    sources = {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.glob('pack-*')}
    cmd = ('-c repack.midxNewLayerThreshold=2 repack -dn --geometric=2 --max-pack-size=1m '
           '--write-midx=incremental --write-bitmap-index')
    native = r.exe != GIT
    before = native and r.name.endswith('-before')
    late = native and r.name == 'tip-bases-rev-late'
    removed = []
    saved = []

    def peer():
        check((chain.read_bytes() == prior) == before, 'wrong publication boundary')
        fresh = sorted(set(r.packs.glob('*.idx')) - sources.keys())
        check(len(fresh) >= 2, 'expected multiple new indexes')
        if late:
            gone, = [p for p in sources if not p.exists()]
            check(gone.suffix == '.idx' and gone not in bases, 'unexpected first retirement')
            removed.append(gone)
        else:
            check(all(p.exists() for p in sources), 'early retirement')
        if not before:
            r.git('multi-pack-index verify')
            r.git('rev-list --test-bitmap HEAD')
        if native:
            check(all(p.with_suffix('.keep').exists() for p in fresh), 'unprotected split output')
            path = fresh[-1]
            if reverse:
                path = reverse
            elif bases:
                path = bases[1] if before else bases[2]
                if r.name == 'tip-bases-middle':
                    path = chain.with_name('multi-pack-index-' + prior.splitlines()[1].decode() + '.midx')
            if r.name == 'tip-split-marker':
                path = path.with_suffix('.promisor')
                path.write_bytes(b'peer\n')
            else:
                replacement = r.base / 'peer-index'
                shutil.copyfile(path, replacement)
                replacement.replace(path)
            if path in bases:
                ino, data = sources[path]
                check(path.stat().st_ino != ino and path.read_bytes() == data, 'expected new base generation')
                sources[path] = (path.stat().st_ino, data)
            saved.append((path, path.stat().st_ino, path.read_bytes()))
            r.refusal = r.snapshot()

    point = 'after-link midx' if before else 'after-rename multi-pack-index-chain'
    if late:
        point = 'after-rename .idx-retiring'
    r.overlap(cmd, point, 'branch peer', pause_candidate=True, receipt=peer,
              success=(not native, True), expected_status=128 if native else 0)
    if native:
        path, ino, data = saved[0]
        check((path.stat().st_ino, path.read_bytes()) == (ino, data), 'lost peer replacement')
        # The index set aside first is back beside its pack, also in the late case.
        check(len(removed) == late, 'missed retirement')
        check(all((p.stat().st_ino, p.read_bytes()) == old for p, old in sources.items()), 'lost donor')
        check((chain.read_bytes() == prior) == before, 'unexpected chain change')
    if bases:
        check(len(chain.read_bytes().splitlines()) == (3 if before else 1), 'wrong absorbed prefix')
        check(all(p.read_bytes() == sources[p][1] for p in bases), 'changed base index')
    check(not list(r.packs.glob('*.keep')), 'leaked split pin')
    r.git('multi-pack-index verify')
    r.git('fsck --strict --full')


@case('tip-rollup')
@case('tip-chain')
@case('tip-layer')
@case('tip-keep')
@case('tip-ages')
def tip_rollup(r):
    for rev in (b'HEAD^\n', b'HEAD\n^HEAD^\n'):
        r.git('pack-objects --revs .git/objects/pack/pack', rev)
    r.git('prune-packed')
    r.git('multi-pack-index write --incremental')
    sources = sorted(r.packs.glob('*.pack'))
    check(len(sources) == 2, 'expected two indexed packs')
    chain = r.packs / 'multi-pack-index.d/multi-pack-index-chain'
    prior = chain.read_bytes()
    cmd = '-c repack.midxNewLayerThreshold=2 repack -dn --geometric=2 --write-midx=incremental'
    receipts = {}

    def peer():
        check(chain.read_bytes() != prior, 'chain not replaced')
        if r.exe != GIT:
            check((r.packs / 'multi-pack-index.lock').is_file(), 'released flat lock before chain publication')
        check(all(p.exists() for p in sources), 'retirement before chain publication')
        r.git('multi-pack-index verify')
        if r.name == 'tip-rollup':
            return
        if r.name == 'tip-keep':
            path = sources[0].with_suffix('.keep')
            r.git(['index-pack', '--keep=peer', sources[0]])
        else:
            # Independently generate Git's file and install it atomically
            # while the candidate is stopped at chain publication.
            other = r.base / 'peer.git'
            r.git(['init', '--bare', '-q', '--object-format=' + r.git('rev-parse --show-object-format').decode(), other])
            replacement, = set(r.packs.glob('*.pack')) - set(sources)
            source = sources[0] if r.name == 'tip-ages' else replacement
            dest = other / 'objects/pack'
            for suffix in ('.pack', '.idx'):
                shutil.copyfile(source.with_suffix(suffix), dest / source.with_suffix(suffix).name)
            if r.name == 'tip-ages':
                path = source.with_suffix('.mtimes')
                r.git('repack --cruft -dn --no-write-bitmap-index', cwd=other)
                (dest / path.name).replace(path)
            else:
                path = chain if r.name == 'tip-chain' else chain.with_name('multi-pack-index-' + chain.read_text().strip() + '.midx')
                r.git('multi-pack-index write --incremental', cwd=other)
                tmp = dest / 'multi-pack-index.d' / path.name
                check(tmp.read_bytes() == path.read_bytes(), 'Git generated a different layer')
                tmp.replace(path)
        receipts[path] = (path.stat().st_ino, path.read_bytes())

    r.overlap(cmd, 'after-rename multi-pack-index-chain', 'branch peer HEAD', pause_candidate=True,
              receipt=peer, success=(True if r.name == 'tip-rollup' else None, True))
    if r.name == 'tip-rollup':
        check(not (r.packs / 'multi-pack-index.lock').exists(), 'leaked flat lock after rollup')
        check(not any(p.exists() for p in sources), 'did not retire replaced inputs')
    elif r.exe != GIT:
        for path, receipt in receipts.items():
            check((path.stat().st_ino, path.read_bytes()) == receipt, 'overwrote peer')
        for path in sources if r.name in ('tip-chain', 'tip-layer') else sources[:1]:
            check(path.exists() and path.with_suffix('.idx').exists(), 'retired despite changed receipt')
    r.git('multi-pack-index verify')


@case('midx-expire')
def midx_expire(r):
    blob = r.oid(':one')
    cmd, _ = writers.prepare(r, 'expire-midx')
    r.overlap(cmd, 'after-rename multi-pack-index', 'multi-pack-index write',
              pause_candidate=True, success=(None, True))
    r.expect(r.git('cat-file blob ' + blob) == b'one', 'lost duplicate during expiry')


@case('add-staged-pack')
@case('commit-staged-pack')
def staged_pack(r):
    # Compare a normal write with the same write while a peer's unpublished
    # pack is readable. The peer is free to abandon its files at any time.
    (r.root / 'three').write_bytes(b'three\n')
    if r.name == 'add-staged-pack':
        oid = r.git('hash-object -w three').decode()
        cmd, ref = 'add three', ':three'
    else:
        r.git('add three')
        tree = r.git('write-tree').decode()
        oid = r.git(['commit-tree', tree, '-p', r.b, '-m', 'three']).decode()
        cmd, ref = 'commit -qm three', 'HEAD'
    loose = r.dot / 'objects' / oid[:2] / oid[2:]
    prefix = r.packs / f'.tmp-{os.getpid()}-pack'
    if r.exe != GIT:
        r.git(['pack-objects', prefix], (oid + '\n').encode())
    loose.unlink()
    if r.exe != GIT:
        check(r.run('cat-file -t ' + oid, exe=r.exe).returncode == 0, 'staged member not readable')
    p = r.run(cmd, exe=r.exe)
    r.detail.append(str(p.returncode))
    check(not p.returncode, (cmd, p.returncode, p.stderr[:180]))
    for file in r.packs.glob(prefix.name + '-*'):
        file.unlink()
    r.expect(r.oid(ref) == oid, 'writer published a different object')
    r.expect(not r.run('cat-file -e ' + oid).returncode, 'entry has no stored object')


@case('read-midx-moved')
def read_midx_moved(r):
    oid = r.oid('HEAD:two')
    r.git('repack -ad')
    r.git('multi-pack-index write --incremental')
    directory = r.packs / 'multi-pack-index.d'
    layer, = directory.glob('*.midx')
    r.commit('three')

    def replace_chain():
        r.expect(not layer.exists(), 'repack did not retire the layer')
        r.git('multi-pack-index write --incremental')
        r.expect(not layer.exists() and list(directory.glob('*.midx')), 'chain did not change')

    r.overlap('cat-file blob ' + oid, 'open ' + layer.relative_to(r.dot).as_posix(),
              'repack -ad', pause_candidate=True, expected_stdout=b'two\n', receipt=replace_chain)


@case('read-moved-twice')
@case('read-loose-moved')
@case('read-pack-moved')
def read_moved(r):
    oid = r.oid('HEAD:two')
    if r.name == 'read-pack-moved':
        r.git('repack -ad')
        original, = r.packs.glob('pack-*.pack')
        r.commit('three')  # force a different pack name
    else:
        original = r.dot / 'objects' / oid[:2] / oid[2:]
    def move_again():
        first_pack, = r.packs.glob('pack-*.pack')
        r.commit('three')
        r.git('repack -ad')
        r.expect(not first_pack.exists(), 'second repack did not retire the first pack')

    r.expect(original.is_file(), 'missing source before reader starts')
    r.overlap('cat-file blob ' + oid, 'open ' + original.relative_to(r.dot).as_posix(),
              'repack -ad', pause_candidate=True, expected_stdout=b'two\n',
              next_gate=('.pack', move_again) if r.name == 'read-moved-twice' else None,
              receipt=lambda: r.expect(not original.exists(), 'repack did not retire the source'))


@case('pack')
@case('reverse')
@case('idx')
def receive(r):
    r.git('repack -ad')
    payload = r.run('pack-objects --stdout --revs', b'HEAD\n^HEAD~\n').stdout
    stem = 'pack-' + payload[-20:].hex()
    point = {'pack': 'after-link .pack', 'reverse': 'after-link .rev', 'idx': 'after-link .idx'}[r.name]
    r.overlap('index-pack --stdin --rev-index', point, 'multi-pack-index write',
              pause_candidate=True, stdin=payload)
    for ext in ['pack', 'rev', 'idx']:
        r.expect((r.packs / f'{stem}.{ext}').is_file(), f'missing received {ext}')
    listed = (stem + '.idx').encode() in (r.packs / 'multi-pack-index').read_bytes()
    r.expect(listed == (r.name == 'idx'), 'wrong MIDX visibility at ' + point)


@case('bitmap')
@case('mtimes')
def sidecar(r):
    cruft = r.name == 'mtimes'
    if cruft:
        blob = r.git('hash-object -w --stdin', b'cruft')
    ext = '.mtimes' if cruft else '.bitmap'
    op = 'rename ' if r.exe == GIT else 'link '
    cmd = 'repack -ad ' + ('--cruft' if cruft else '--write-bitmap-index')
    r.overlap(cmd, op + ext, 'rev-list --objects --all', pause_candidate=True)
    for f in r.packs.glob('*' + ext):
        r.expect(f.with_suffix('.idx').exists() and f.with_suffix('.pack').exists(), 'orphan ' + ext)
    r.expect(any(r.packs.glob('*' + ext)), 'missing ' + ext)
    if cruft:
        r.expect(r.git('cat-file blob ' + blob.decode()) == b'cruft', 'LOST cruft')
    else:
        r.git('rev-list --test-bitmap HEAD')


@case('staging-before-link')
@case('staging-after-link')
def staging_directory(r):
    (r.root / 'one').write_bytes(b'staged data\n')
    oid = r.git('hash-object one').decode()
    objects = r.dot / 'objects'
    peer = {}

    def replace():
        if r.exe == GIT:
            # Git has already published its blob when the index rename stops.
            directory = objects / 'tmp_objdir-peer'
            name = 'pending'
        else:
            directory, = objects.glob('tmp_objdir-fori-*')
            staged, = directory.iterdir()
            name = staged.name
            directory.rename(r.base / 'moved')
        directory.mkdir()
        path = directory / name
        path.write_bytes(b'peer data')
        peer[path] = path.stat().st_ino

    phase = 'link' if r.name == 'staging-before-link' else 'after-link'
    point = 'rename /index' if r.exe == GIT else phase + ' ' + oid[2:]
    r.overlap('add one', point, 'branch peer', pause_candidate=True, receipt=replace)
    check(r.oid(':one') == oid and r.git('cat-file blob :one') == b'staged data', 'wrong staged object')
    check(r.oid('peer') == r.b, 'lost peer branch')
    (path, inode), = peer.items()
    check(path.stat().st_ino == inode and path.read_bytes() == b'peer data', 'lost peer file')
    if r.exe != GIT:
        check(not list((r.base / 'moved').iterdir()), 'private link left in moved directory')


@case('retire-loose-file')
@case('retire-loose-directory')
@case('retire-loose-neighbor')
@case('retire-loose-repack')
def retire_loose(r):
    data = b'private cleanup after publication\n'
    oid = r.git('hash-object --stdin', data).decode()
    objects = r.dot / 'objects'
    public = objects / oid[:2] / oid[2:]
    peer = {}

    def image(path):
        return path.stat().st_ino, path.read_bytes() if path.is_file() else None

    donors = {}
    if r.name.endswith('repack'):
        r.git('hash-object -w --stdin', data)
        name = r.git('pack-objects .git/objects/pack/pack', (oid + '\n').encode()).decode()
        r.git('prune-packed')
        check(not public.exists(), 'source is not pack-only')
        for ext in ('pack', 'idx'):
            path = r.packs / f'pack-{name}.{ext}'
            donors[path] = image(path)
        cmd, stdin, stdout = 'repack -Adn', b'', b''
    else:
        cmd, stdin, stdout = 'hash-object -w --stdin', data, (oid + '\n').encode()

    def replace():
        peer[public] = image(public)
        if r.exe == GIT:
            # Git writes directly under the fanout, outside this directory.
            directory = objects / 'tmp_objdir-peer'
            directory.mkdir()
            source = directory / 'draft'
        else:
            directory, = objects.glob('tmp_objdir-fori-*')
            source, = directory.iterdir()
            check(source.samefile(public), 'missing private link at publication')
        if r.name.endswith('directory'):
            directory.rename(r.base / 'moved')
            directory.mkdir()
            peer[directory] = image(directory)
        elif r.name.endswith('file'):
            # A different inode with identical bytes is still not ours.
            draft = r.base / 'peer'
            draft.write_bytes(public.read_bytes())
            draft.replace(source)
            peer[source] = image(source)
        else:
            path = directory / 'neighbor'
            path.write_bytes(b'peer')
            peer[path] = image(path)

    status = r.overlap(cmd, 'after-link ' + oid[2:], 'branch peer', pause_candidate=True,
                       receipt=replace, stdin=stdin, success=(r.exe == GIT, True),
                       expected_stdout=stdout if r.exe == GIT else b'')
    check(status == (0 if r.exe == GIT else 128, 0), status)
    blob = r.run('cat-file blob ' + oid)
    check(not blob.returncode and blob.stdout == data and r.oid('peer') == r.b, 'lost published object or peer')
    for path, prior in peer.items():
        check(image(path) == prior, ('changed receipt', path))
    if r.exe != GIT:
        for path, prior in donors.items():
            check(image(path) == prior, ('retired donor after failed cleanup', path))
    retry = r.run(cmd, stdin, r.exe)
    check(not retry.returncode and retry.stdout == stdout, retry)
    check(not any(path.exists() for path in donors), 'successful retry left donor')
    for path, prior in peer.items():
        check(image(path) == prior, ('retry changed receipt', path))


@case('restore-linked-blob')
@case('restore-linked-commit')
@case('restore-linked-import')
def restore_link(r):
    blob = r.name.endswith('blob')
    importing = r.name.endswith('import')
    data = b''
    (r.root / 'one').write_bytes(b'pending\n')
    if importing:
        oid = r.git('hash-object one').decode()
        cmd = '-c core.bigFileThreshold=1 -c fastimport.unpacklimit=10 fast-import --quiet'
        data = (b'commit refs/heads/imported\ncommitter A <a@b> 1750000000 +0000\ndata 1\nx\n'
                b'M 644 inline one\ndata <<END\npending\nEND\n\ndone\n')
    elif blob:
        oid = r.git('hash-object one').decode()
        cmd = 'add one'
    else:
        r.git('add one')
        who = r.git('var GIT_AUTHOR_IDENT')
        body = b'tree ' + r.git('write-tree') + b'\nparent ' + r.b.encode()
        body += b'\nauthor ' + who + b'\ncommitter ' + who + b'\n\npending\n'
        oid = r.git('hash-object -t commit --stdin', body).decode()
        cmd = 'commit -m pending'
    path = r.dot / 'objects' / oid[:2] / oid[2:]

    def pack():
        check(path.is_file(), 'missing loose source')
        r.git('pack-objects .git/objects/pack/pack', (oid + '\n').encode())
        r.git('prune-packed')
        check(not path.exists(), 'peer did not consume loose name')

    # fori moves a commit object into place; Git links it.
    moved = not blob and not importing and r.exe != GIT
    point = 'rename /index' if blob and r.exe == GIT else ('after-exclusive ' if moved else 'after-link ') + oid[2:]
    if importing and r.exe == GIT:
        point = 'rename refs/heads/imported'
    r.overlap(cmd, point, 'rev-parse HEAD', pause_candidate=True, receipt=pack, stdin=data)
    ref = 'imported:one' if importing else ':one' if blob else 'HEAD'
    check(r.oid(ref) == oid, 'unexpected published ID')
    if r.exe != GIT:
        check(path.is_file(), 'writer did not restore loose name')


@case('pending-stash', True)
@case('pending-commit')
@case('pending-add')
@case('pending-merge')
@case('pending-rebase')
def pending_object(r):
    action = r.name.removeprefix('pending-')
    who = r.git('var GIT_AUTHOR_IDENT')
    parents = [r.b]
    message = b'pending\n'
    if action in ('merge', 'rebase'):
        r.git('switch -qc side HEAD~')
        side = r.commit('other')
        r.git('switch -q main')
        tree = r.git('merge-tree --write-tree main side')
        if action == 'merge':
            parents.append(side)
            cmd = 'merge -m pending side'
        else:
            parents = [side]
            message = b'two\n'
            cmd = 'rebase side'
    else:
        (r.root / 'one').write_bytes(b'pending\n')
        if action != 'add':
            r.git('add one')
            tree = r.git('write-tree')
        cmd = {'add': 'add one', 'commit': 'commit -m pending', 'stash': 'stash push -m pending'}[action]
        if action == 'stash':
            message = b'index on main: ' + r.git('rev-parse --short HEAD') + b' two\n'
    if action == 'add':
        oid = r.git('hash-object one').decode()
    else:
        body = b'tree ' + tree + b'\n' + b''.join(b'parent ' + p.encode() + b'\n' for p in parents)
        body += b'author ' + who + b'\ncommitter ' + who + b'\n\n' + message
        oid = r.git('hash-object -t commit --stdin', body).decode()
    path = r.dot / 'objects' / oid[:2] / oid[2:]
    check(not path.exists(), 'fixture already published object')

    def collect():
        check(path.is_file(), 'missing loose object at publication gate')
        for task in ('maintenance run --no-detach --task=loose-objects', 'prune-packed'):
            r.run(task, exe=FORI).check_returncode()
        pack, = r.packs.glob('loose-*.pack')
        check(oid.encode() in r.git(['verify-pack', '-v', pack]), 'maintenance missed pending object')
        check(path.is_file(), 'collector consumed pending loose copy')
        r.git('repack -ad')
        check(not pack.exists(), 'repack did not retire loose-object pack')

    gate = 'after-exclusive ' if action == 'commit' and r.exe != GIT else 'after-link '
    point = 'rename /index' if action == 'add' else gate + oid[2:]
    r.overlap(cmd, point, 'rev-parse HEAD', pause_candidate=True, receipt=collect)
    name = {'stash': 'refs/stash^2', 'add': ':one'}.get(action, 'HEAD')
    check(r.oid(name) == oid, 'writer published unexpected ID')
    r.git('cat-file -e ' + oid)


@case('cruft-rewrite-peer')
def cruft_rewrite_peer(r):
    oid = r.git('hash-object -w --stdin', b'survivor').decode()
    r.git('repack --cruft -dn')
    table, = r.packs.glob('*.mtimes')
    r.git('commit --allow-empty -qm advance')
    payload = table.read_bytes()
    peer = r.base / 'peer.mtimes'
    peer.write_bytes(payload)
    os.utime(peer, (1200000000,) * 2)
    inode = peer.stat().st_ino

    # Git replaces the table; fori reuses it after publishing the ordinary
    # pack. Give the peer the last rename before fori checks that source.
    point = 'after-rename .mtimes' if r.exe == GIT else 'after-link .idx'
    r.overlap('repack --cruft -dn --cruft-expiration=@1200000000', point, 'branch peer',
              pause_candidate=True, receipt=lambda: peer.replace(table), success=(r.exe == GIT, True))
    check(table.stat().st_ino == inode and table.stat().st_mtime == 1200000000, 'freshened peer table')
    check(table.read_bytes() == payload and r.git('cat-file blob ' + oid) == b'survivor', 'lost cruft receipt')


@case('cruft-index-last')
def cruft_index_last(r):
    oid = r.git('hash-object -w --stdin', b'cruft').decode()
    loose = r.dot / 'objects' / oid[:2] / oid[2:]
    os.utime(loose, (1750000000,) * 2)

    def inspect():
        table, = r.packs.glob('*.mtimes')
        check(not table.with_suffix('.idx').exists(), 'visible cruft index before age publication completed')
        check(int.from_bytes(table.read_bytes()[12:16], 'big') == 1750000000, 'wrong cruft age')
        check(loose.exists(), 'retired loose input before index publication')

    point = 'after-rename .mtimes' if r.exe == GIT else 'after-link .mtimes'
    r.overlap('repack --cruft -dn', point, 'branch peer', pause_candidate=True, receipt=inspect)
    check(r.git('cat-file blob ' + oid) == b'cruft', 'lost cruft object')


@case('cruft-limit-source')
@case('cruft-limit-output')
def cruft_limit_peer(r):
    ages = {}
    for i in range(2):
        data = hashlib.shake_256(bytes([i])).digest(1 << 19)
        oid = r.git('hash-object -w --stdin', data).decode()
        ages[oid] = 1500000000 + i
        os.utime(r.dot / 'objects' / oid[:2] / oid[2:], (ages[oid],) * 2)
        (r.root / f'live{i}').write_bytes(hashlib.shake_256(b'live' + bytes([i])).digest(1 << 19))
    r.git('add live0 live1')
    r.git('commit -qm live')
    r.git('repack --cruft -dn')
    donor, = r.packs.glob('*.mtimes')
    sources = {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.iterdir() if p != donor}
    live = r.git('rev-list --objects --no-object-names HEAD').splitlines()
    source_edit = r.name == 'cruft-limit-source'
    cmd = 'repack --cruft -dn --max-pack-size=1m'
    if r.exe == GIT:
        r.overlap(cmd, 'after-rename .mtimes', 'branch peer', pause_candidate=True)
    else:
        first = []
        replacement = r.base / 'peer.mtimes'

        def inspect():
            table, = set(r.packs.glob('*.mtimes')) - {donor}
            check(not table.with_suffix('.idx').exists(), 'early split index')
            first.append(table)

        def replace():
            check(first[0].with_suffix('.idx').exists(), 'first split not installed')
            check(first[0].with_suffix('.keep').exists(), 'first split not protected')
            target = donor if source_edit else first[0]
            replacement.write_bytes(target.read_bytes())
            os.link(replacement, r.base / 'witness')
            replacement.replace(target)
            r.refusal = r.snapshot()

        r.overlap(cmd, 'after-link .mtimes', 'branch peer', pause_candidate=True, receipt=inspect,
                  next_gate=('.mtimes', replace), success=(source_edit, True), expected_status=0 if source_edit else 128)
        target = donor if source_edit else first[0]
        check(target.samefile(r.base / 'witness'), 'lost peer table')
        # A changed source skips just that retirement. A changed replacement
        # breaks the proof for every donor, including the ordinary one.
        for p, old in sources.items():
            if source_edit and p.stem != donor.stem:
                check(not p.exists(), 'ordinary source not retired')
            else:
                check((p.stat().st_ino, p.read_bytes()) == old, 'retired disputed source')
        if source_edit:
            plain = [p for p in r.packs.glob('*.idx') if not p.with_suffix('.mtimes').exists()]
            rows = [row.split()[1] for p in plain for row in r.git('show-index', p.read_bytes()).splitlines()]
            check(len(plain) > 1 and sorted(rows) == sorted(live), 'wrong ordinary replacement')
        check(not list(r.packs.glob('*.keep')), 'leaked split pin')
        r.git('fsck --strict --full')
        r.run(cmd, exe=r.exe).check_returncode()
    tables = list(r.packs.glob('*.mtimes'))
    check(len(tables) == 2, 'missing split tables')
    for table in tables:
        oid = r.git(['verify-pack', '-v', table.with_suffix('.idx')]).split()[0].decode()
        check(ages.pop(oid) == int.from_bytes(table.read_bytes()[12:16], 'big'), 'wrong split age')
    check(not ages, 'lost cruft object')


@case('gc-cruft-size')
@case('gc-cruft-config')
@case('cruft-size')
def cruft_size(r):
    # Two incompressible objects cross the minimum by just the encoding overhead.
    ages = {}
    for i in range(2):
        oid = r.git('hash-object -w --stdin', hashlib.shake_256(bytes([i])).digest(1 << 19)).decode()
        path = r.dot / 'objects' / oid[:2] / oid[2:]
        ages[oid] = (int(time.time()) - 86400 if r.name.startswith('gc-') else 1500000000) + i
        os.utime(path, (ages[oid], ages[oid]))
    r.git('repack --cruft -dn')
    point = 'after-rename .mtimes' if r.exe == GIT else 'after-link .mtimes'
    cmd = {'gc-cruft-size': '-c gc.maxCruftSize=2M gc --no-detach --max-cruft-size=1M',
           'gc-cruft-config': '-c gc.maxCruftSize=1M gc --no-detach'}.get(r.name, 'repack --cruft -dn --max-cruft-size=1M')
    r.overlap(cmd, point, 'branch concurrent', pause_candidate=True)
    tables = list(r.packs.glob('*.mtimes'))
    check(len(tables) == 2, 'expected split cruft packs')
    actual = {}
    for table in tables:
        check(table.with_suffix('.pack').stat().st_size <= 1 << 20, 'oversized pack')
        oid = r.git(['verify-pack', '-v', table.with_suffix('.idx')]).split()[0].decode()
        actual[oid] = int.from_bytes(table.read_bytes()[12:16], 'big')
    check(actual == ages, 'lost age during split')
    if r.name == 'cruft-size' and r.exe != GIT:
        for i, oid in enumerate(ages):
            check(r.git('hash-object -w --stdin', hashlib.shake_256(bytes([i])).digest(1 << 19)).decode() == oid,
                  'failed to freshen object')
            ages[oid] += 1000
            os.utime(r.dot / 'objects' / oid[:2] / oid[2:], (ages[oid], ages[oid]))
        r.run(cmd, exe=r.exe).check_returncode()
        current = list(r.packs.glob('*.mtimes'))
        check(len(current) == 2 and not set(current).intersection(tables), 'reused superseded cruft packs')
        for table in current:
            oid = r.git(['verify-pack', '-v', table.with_suffix('.idx')]).split()[0].decode()
            check(int.from_bytes(table.read_bytes()[12:16], 'big') == ages.pop(oid), 'lost newer age')
        check(not ages, 'missing split age')


@case('gc-archive')
@case('gc-archive-peer')
@case('gc-archive-root')
@case('gc-archive-swap')
def gc_archive(r):
    archive = r.base / 'pack'
    archive.mkdir()
    oid = r.git('hash-object -w --stdin', b'only in old cruft').decode()
    path = r.dot / 'objects' / oid[:2] / oid[2:]
    age = 1500000000
    os.utime(path, (age, age))
    r.git('repack --cruft -dn')
    check(not path.exists(), 'expected packed-only object')
    point = 'unlink .mtimes' if r.exe == GIT else 'after-link .mtimes'
    cmd = ['gc', '--no-detach', '--cruft', '--prune=now', '--expire-to=' + str(archive / 'pack')]
    conflict = r.name != 'gc-archive' and r.exe != GIT

    def inspect():
        table, = archive.glob('*.mtimes')
        check(r.git(['verify-pack', '-v', table.with_suffix('.idx')]).split()[0].decode() == oid, 'wrong archive')
        check(int.from_bytes(table.read_bytes()[12:16], 'big') == age, 'lost archived age')
        if conflict:
            if r.name in ('gc-archive-peer', 'gc-archive-swap'):
                table.rename(archive / 'peer')
                if r.name == 'gc-archive-swap':
                    table.write_bytes((archive / 'peer').read_bytes())
            else:
                r.git('update-ref refs/tags/rescue ' + oid)
            r.refusal = r.snapshot()

    r.overlap(cmd, point, 'branch peer HEAD', pause_candidate=True, receipt=inspect, success=(not conflict, True))
    if conflict:
        check(r.git('cat-file blob ' + oid) == b'only in old cruft', 'lost object after archive changed')
        # Later guards refuse too: only the link check can tell a copy from the file it linked.
        if r.name == 'gc-archive-swap':
            check(b'changed during link publication' in r.gated_stderr, r.gated_stderr)
    else:
        check(r.run('cat-file -e ' + oid).returncode, 'expired object still present')


@case('gc-archive-late')
def gc_archive_late(r):
    # An archive which changes between two expirations must stop the second.
    archive = r.base / 'pack'
    archive.mkdir()
    blob = r.git('hash-object -w --stdin', b'only in old cruft').decode()
    tree = r.git('mktree', f'100644 blob {blob}\tf\n'.encode()).decode()
    for oid in (blob, tree):
        os.utime(r.dot / 'objects' / oid[:2] / oid[2:], (1500000000, 1500000000))
    r.git('repack --cruft -dn')
    # Referring objects are removed first, so the gate holds the tree's removal.
    point = 'unlink .mtimes' if r.exe == GIT else 'unlink ' + tree[2:]
    conflict = r.exe != GIT

    def withdraw():
        if conflict:
            table, = archive.glob('*.mtimes')
            table.rename(archive / 'peer')

    r.overlap('gc --no-detach --cruft --prune=now --expire-to=' + str(archive / 'pack'), point, 'branch peer HEAD',
              pause_candidate=True, receipt=withdraw, success=(not conflict, True))
    if conflict:
        check(r.git('cat-file blob ' + blob) == b'only in old cruft', 'lost object after archive changed')
        r.refusal = r.snapshot()


@case('borrowed-geometry')
def borrowed_geometry(r):
    r.git('repack -ad')
    alternate = r.base / 'alternate'
    alternate.mkdir()
    r.packs.rename(alternate / 'pack')
    r.packs.mkdir()
    link = r.dot / 'objects/info/alternates'
    link.write_bytes(os.fsencode(alternate) + b'\n')
    borrowed, = (alternate / 'pack').glob('*.pack')
    before = borrowed.stat().st_ino, borrowed.read_bytes()
    r.commit('three')
    r.commit('four')
    r.git('repack -ld')
    marker = borrowed.with_suffix('.keep')
    cmd = 'repack -d --geometric=2 --write-midx --write-bitmap-index'
    r.overlap(cmd, 'after-rename multi-pack-index', 'branch peer',
              pause_candidate=True, receipt=lambda: marker.write_text('peer'))
    check(marker.read_text() == 'peer' and before == (borrowed.stat().st_ino, borrowed.read_bytes()),
          'borrowed pack or peer marker changed')
    link.unlink()
    r.git('multi-pack-index verify')
    r.git('rev-list --test-bitmap HEAD')
    r.git('fsck --full --strict')


@case('kept-geometry')
def kept_geometry(r):
    r.git('repack -ad')
    kept, = r.packs.glob('*.pack')
    marker = kept.with_suffix('.keep')
    marker.write_text('original')
    inode = kept.stat().st_ino
    r.commit('three')
    r.git('repack -d')
    r.commit('four')
    r.git('repack -d')
    def peer():
        check(kept.stat().st_ino == inode, 'kept input retired before publication')
        replacement = r.base / 'keep'
        replacement.write_text('peer')
        replacement.replace(marker)
    cmd = 'repack -d --geometric=2 --write-midx --write-bitmap-index --pack-kept-objects'
    r.overlap(cmd, 'after-rename multi-pack-index', 'branch peer', pause_candidate=True, receipt=peer)
    check(kept.stat().st_ino == inode and marker.read_text() == 'peer', 'lost kept input or peer marker')
    r.git('rev-list --test-bitmap HEAD')


@case('bitmap-to-midx')
@case('midx-to-plain')
def replace_bitmap(r):
    to_midx = r.name == 'bitmap-to-midx'
    r.git('repack -adb' if to_midx else 'repack -adbm')
    old, = r.packs.glob('*.bitmap')
    r.commit('three')
    cmd = 'repack -bm' if to_midx else 'repack -Ad --write-midx'
    r.overlap(cmd, 'after-rename multi-pack-index', 'branch peer', pause_candidate=True)
    check(not old.exists(), 'superseded bitmap retained')
    r.git('multi-pack-index verify')
    if to_midx:
        r.git('rev-list --test-bitmap HEAD')


@case('partial-bitmap-peer')
def partial_bitmap_peer(r):
    r.git('repack -ad')
    for name in ('three', 'four'):
        r.commit(name)
        r.git('repack -d')
    old = set(r.packs.glob('*.idx'))
    check(len(old) == 3, 'expected a rollup')
    conflict = r.exe != GIT
    def peer():
        oid = r.git('hash-object -w --stdin', b'late object')
        r.git('pack-objects .git/objects/pack/pack', oid + b'\n')
        if conflict:
            r.refusal = r.snapshot()
    cmd = 'repack -d --geometric=2 --write-midx --write-bitmap-index'
    point = 'after-link .idx' if conflict else 'after-rename multi-pack-index'
    r.overlap(cmd, point, 'branch peer', pause_candidate=True, receipt=peer, success=(not conflict, True))
    if conflict:
        check(all(p.exists() for p in old) and not (r.packs / 'multi-pack-index').exists(),
              'retired or published against changed MIDX membership')


@case('hunk-editor-save')
def hunk_editor_save(r):
    (r.root/'two').write_bytes(b'changed\n')
    edited = b'@@ -1 +1 @@\n-two\n+edited\n'
    (r.dot/'replacement').write_bytes(edited)
    editor = r.dot/'editor'
    editor.write_text('#!/bin/sh\nset -e\necho "$1" >.git/draft-name\nmv .git/replacement "$1"\n')
    editor.chmod(0o755)
    r.env.update(GIT_EDITOR='.git/editor', TERM='dumb')
    result = r.run('add -p -- two', b'e\nn\n', exe=r.exe)
    check(not result.returncode and not result.stderr, result.stderr)
    check(r.git('show :two') == b'edited' and (r.root/'two').read_bytes() == b'changed\n', 'wrong edited hunk')
    if r.exe != GIT:
        saved = r.root/(r.dot/'draft-name').read_text().strip()
        check(saved.read_bytes() == edited, 'removed editor replacement')


@case('checkout-empty-smudge')
def checkout_empty_smudge(r):
    r.git('config core.checkStat minimal')
    for direction in ('clean', 'smudge'):
        r.git(['config', 'filter.test.' + direction, f'echo {direction} >>.git/calls; false'])
    (r.root/'.gitattributes').write_bytes(b'*.disable filter=test\n')
    file = r.root/'test.disable'
    file.write_bytes(b'test\n')
    add = r.run(['-c', 'filter.test.clean=', 'add', file.name], exe=r.exe)
    check(not add.returncode and not add.stderr, add.stderr)
    file.unlink()
    checkout = r.run(['-c', 'filter.test.smudge=', 'checkout', '--', file.name], exe=r.exe)
    check(not checkout.returncode and not checkout.stderr, checkout.stderr)
    check(not (r.dot/'calls').exists(), 'unexpected filter on checkout output')
    check(file.read_bytes() == b'test\n' and r.git('show :test.disable') == b'test', 'incorrect checkout')
    r.git('-c filter.test.clean= commit -qm base')
    file.write_bytes(b'edit\n')
    r.git('-c filter.test.clean= add test.disable')
    file.unlink()
    restore = r.run('-c filter.test.smudge= restore -SW --source=HEAD -- test.disable', exe=r.exe)
    check(not restore.returncode and not restore.stderr, restore.stderr)
    check(not (r.dot/'calls').exists(), 'unexpected filter on staged restore output')
    check(file.read_bytes() == b'test\n' and r.git('show :test.disable') == b'test', 'incorrect staged restore')


@case('commit-racy-filter')
def commit_racy_filter(r):
    (r.dot/'info').mkdir(exist_ok=True)
    (r.dot/'info/attributes').write_text('*.r filter=lower\n')
    r.git('config filter.lower.required true')
    r.git(['config', 'filter.lower.clean', 'tr A-Z a-z'])
    future = int(time.time()) + 7200
    for name in ('a.r', 'b.r', 'c.r'):
        path = r.root/name
        path.write_bytes(b'ABC\n')
        os.utime(path, (future, future))
    r.git('add a.r b.r c.r')
    r.git(['config', 'filter.lower.clean', 'echo %f >>.git/calls; '
           'if test %f = c.r; then printf "XYZ\\n" >b.r; touch -r a.r b.r; fi; tr A-Z a-z'])
    result = r.run('commit -qm filtered', exe=r.exe)
    check(not result.returncode, result.stderr)
    check(b'size: 4\t' in r.git('ls-files --debug a.r'), 'unchanged filtered file smudged')
    check(r.git('show HEAD:b.r') == b'abc' and (r.root/'b.r').read_bytes() == b'XYZ\n', 'lost filter edit')
    if r.exe != GIT:
        check((r.dot/'calls').read_text().splitlines() == ['a.r', 'b.r', 'c.r'], 'filter replay')
        check(b'size: 0\t' in r.git('ls-files --debug b.r'), 'certified rewritten filter input')


@case('filter-limit-local-peer')
@case('filter-limit-out-peer')
def filter_limit_peer(r):
    external = r.name == 'filter-limit-out-peer'
    for name in ('left', 'right'):
        (r.root / name).write_bytes(hashlib.shake_256(name.encode()).digest(1 << 19))
    r.git('add left right')
    r.git('commit -qm filtered')
    r.git('read-tree --empty')
    r.git('repack -adn')
    original, = r.packs.glob('*.idx')
    donor = {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.iterdir()}
    dest = r.base / 'other/pack' if external else r.packs
    dest.mkdir(parents=True, exist_ok=True)
    cmd = ['repack', '-adn', '--max-pack-size=1m', '--filter=blob:none']
    if external:
        cmd.append('--filter-to=' + str(dest / 'pack'))
    if r.exe == GIT:
        r.overlap(cmd, 'unlink .idx', 'branch peer', pause_candidate=True)
    else:
        def move():
            # The first index is the primary. At the second link, protect
            # the peer's replacement of the first filtered index.
            parts = [p for p in dest.glob('*.idx') if p != original]
            large = {r.oid('HEAD:left').encode(), r.oid('HEAD:right').encode()}
            rows = {p: {line.split()[1] for line in r.git('show-index', p.read_bytes()).splitlines()} for p in parts}
            check(len([p for p in parts if rows[p] & large]) == 1, [(p.name, len(rows[p])) for p in parts])
            first, = [p for p in parts if rows[p] & large]
            check(first.with_suffix('.keep').is_file(), 'filtered part not pinned')
            first.rename(r.base / 'peer-index')
            r.refusal = r.snapshot()
        r.overlap(cmd, 'after-link .idx', 'branch peer', pause_candidate=True,
                  next_gate=('.idx', move), success=(False, True), expected_status=128)
        check((r.base / 'peer-index').is_file(), 'lost peer index')
        check(all((p.stat().st_ino, p.read_bytes()) == stamp for p, stamp in donor.items()), 'retired donor')
        check(not list(dest.glob('*.keep')) and not list(r.packs.glob('*.keep')), 'filtered pin leak')
        r.run(cmd, exe=r.exe).check_returncode()
    if external:
        (r.dot / 'objects/info/alternates').write_bytes(os.fsencode(dest.parent) + b'\n')
    check(len(list(dest.glob('*.idx'))) >= 2, 'missing filtered parts')
    r.git('fsck --strict --full')


@case('filter-peer')
def filter_peer(r):
    r.git('read-tree --empty')
    r.git('repack -ad')
    original, = r.packs.glob('*.idx')
    dest = r.base / 'other/pack'
    dest.mkdir(parents=True)
    cmd = ['repack', '-ad', '--filter=blob:none', '--filter-to=' + str(dest / 'pack')]
    if r.exe == GIT:
        r.overlap(cmd, 'unlink .idx', 'branch peer', pause_candidate=True)
        (r.dot / 'objects/info/alternates').write_bytes(os.fsencode(dest.parent) + b'\n')
    else:
        def move():
            idx, = dest.glob('*.idx')
            idx.rename(dest / 'peer')
            r.refusal = r.snapshot()
        r.overlap(cmd, 'after-link .idx', 'branch peer', pause_candidate=True,
                  next_gate=('.idx', move), success=(False, True))
        check(original.exists() and (dest / 'peer').exists(), 'retired after loss of external index')


@case('index-collision-before')
@case('index-collision-after')
@case('index-fresh-before')
@case('index-fresh-after')
@case('index-empty-before')
@case('index-empty-after')
@case('index-midx-before')
@case('index-midx-after')
@case('index-zero-before')
@case('index-zero-after')
@case('index-delta-before')
@case('index-delta-after')
@case('index-crossing-before')
@case('index-crossing-after')
@case('index-outside-before')
@case('index-outside-after')
@case('index-mixed-before')
@case('index-mixed-after')
@case('index-duplicate-before')
@case('index-duplicate-after')
def index_duplicate(r):
    # The native protection index must become visible before the incoming
    # one, while its own pin is live.
    donors = {}
    collision = r.name.startswith('index-collision-')
    if collision:
        blob = r.git('hash-object -w --stdin', b'payload' * 32)
        tree = r.git('mktree', b'100644 blob ' + blob + b'\tf\n')
        tip = r.git(['commit-tree', tree.decode(), '-m', 'tip'])
        data = r.run('pack-objects --stdout', tip + b'\n')
        protected = {tree, blob}
        width = len(blob) // 2
        raw = r.run('pack-objects --stdout', tree + b'\n' + blob + b'\n').stdout
        for version in (2, 3):
            body = raw[:4] + version.to_bytes(4, 'big') + raw[8:-width]
            digest = hashlib.new('sha1' if width == 20 else 'sha256', body).digest()
            r.git('index-pack --stdin', body + digest)
            os.utime(r.packs / f'pack-{digest.hex()}.pack', (1500000000 + version,) * 2)
        r.git('prune-packed')
        donors = {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.iterdir()}
    elif r.name.startswith('index-fresh-'):
        # The local tree points back into the unpublished incoming pack.
        # Do not make its new leaf loose to construct the dependency pack.
        blob = r.git('hash-object -w --stdin', b'only incoming')
        tree = r.git('mktree', b'100644 blob ' + blob + b'\tf\n')
        tip = r.git(['commit-tree', tree.decode(), '-m', 'tip'])
        data = r.run('pack-objects --stdout', tip + b'\n' + blob + b'\n')
        loose = r.dot / 'objects' / blob[:2].decode() / blob[2:].decode()
        loose.unlink()
        protected = {tree, blob}
    elif r.name.startswith('index-empty-'):
        # A marked donor already contains the empty tree, but its in-memory
        # lookup still requires a separate singleton before this receive.
        empty = r.git('mktree')
        other = r.git('hash-object -w --stdin', b'other')
        name = r.git('pack-objects .git/objects/pack/pack', empty + b'\n' + other + b'\n').decode()
        donor = r.packs / f'pack-{name}.pack'
        os.utime(donor, (1500000000,) * 2)
        donor.with_suffix('.promisor').write_bytes(b'prior\n')
        r.git('prune-packed')
        donors = {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.iterdir()}
        tree = r.git('mktree', b'040000 tree ' + empty + b'\td\n')
        data = r.run('pack-objects --stdout', tree + b'\n' + empty + b'\n')
        protected = {empty}
    elif r.name.startswith('index-zero-'):
        # The root commit has a stored tree but no parents. Its protection
        # pack has no rows, yet must follow the same index-last protocol.
        data = r.run('pack-objects --stdout --revs', r.a.encode() + b'\n')
        protected = set()
    elif r.name.startswith(('index-mixed-', 'index-outside-', 'index-crossing-', 'index-delta-', 'index-midx-')):
        # Match the fixed object IDs in index-mixed-tree without changing
        # the dates or identity used by either concurrent writer.
        blob = r.git('hash-object -w --stdin', b'obj')
        tree = r.git('mktree', b'100644 blob ' + blob + b'\tf\n')
        who = b'Test <test@example.org> 1700000000 +0000\n'
        commits = []
        for i in range(4):
            parent = b'parent ' + commits[-1] + b'\n' if commits else b''
            body = (b'tree ' + tree + b'\n' + parent + b'author ' + who + b'committer ' + who +
                    b'\n' + str(i).encode() + b'\n')
            commits.append(r.git('hash-object -t commit -w --stdin', body))
        # An unsent root needs protection independently of the internal
        # parent found before the missing tree refreshes the pack list.
        if r.name.startswith('index-crossing-'):
            # The unsent third commit leads back to the second incoming one.
            sent = [commits[0], commits[1], commits[3]]
            protected = set(commits[:3])
        else:
            sent = commits[1:] if r.name.startswith('index-outside-') else commits
            protected = {commits[0], commits[2]}
        window = 10 if r.name.startswith('index-delta-') else 0
        data = r.run(f'pack-objects --stdout --window={window}', b'\n'.join([*reversed(sent), tree, blob]) + b'\n')
        if r.name.startswith('index-midx-'):
            protected = {blob, tree, *commits[:-1]}
            for group in ([tree], [blob, *commits]):
                name = r.git('pack-objects .git/objects/pack/pack', b'\n'.join(group) + b'\n').decode()
                os.utime(r.packs / f'pack-{name}.pack', (1500000000,) * 2)
                r.git('multi-pack-index write --incremental')
            r.git('prune-packed')
            donors = {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.rglob('*') if p.is_file()}
        else:
            (r.dot / 'objects' / tree[:2].decode() / tree[2:].decode()).unlink()
    else:
        data = r.run('pack-objects --stdout --revs', b'HEAD\n')
        protected = {r.a.encode()}
    data.check_returncode()
    digest = data.stdout[-len(r.b)//2:].hex()
    primary = r.packs / f'pack-{digest}.idx'
    before = r.name.endswith('-before')
    fail = before and r.exe != GIT
    saved = []

    def replace():
        if r.exe == GIT:
            # Git installs the incoming pack first without a temporary pin.
            pin = primary.with_suffix('.keep')
        else:
            pin, = r.packs.glob('*.keep')
            idx = pin.with_suffix('.idx')
            check(idx != primary and not primary.exists(), 'incoming index visible before protection')
            check(pin.with_suffix('.promisor').read_bytes() == b'', 'missing protection marker')
            check(idx.exists() != before, 'wrong protection publication order')
            if r.name.startswith('index-fresh-'):
                check(not loose.exists(), 'fresh leaf published loose before primary')
                if not before:
                    r.git(['verify-pack', idx])
                    check(r.git(['cat-file', 'blob', blob.decode()]) == b'only incoming', 'unreadable fresh leaf')
            pin.rename(r.base / 'old-pin')
        pin.write_bytes(b'peer\n')
        saved.append((pin, pin.stat().st_ino))

    cmd = 'index-pack --stdin --rev-index --promisor=original'
    receipt = b'pack\t' + digest.encode() + b'\n'
    status, _ = r.overlap(cmd, 'after-link .rev' if fail else 'after-link .idx', 'branch peer',
                          pause_candidate=True, stdin=data.stdout, receipt=replace,
                          success=(not fail, True), expected_stdout=b'' if fail else receipt)
    pin, inode = saved[0]
    if fail:
        check(status == 128 and not primary.exists(), 'incoming promise escaped failed protection')
        check(not pin.with_suffix('.idx').exists(), 'published through a replaced pin')
        retry = r.run(cmd, data.stdout, r.exe)
        check(not retry.returncode and retry.stdout == receipt, 'protection retry failed')
    check(pin.stat().st_ino == inode and pin.read_bytes() == b'peer\n', 'lost peer pin')
    check(list(r.packs.glob('*.keep')) == [pin], 'extra protection pin')
    check(primary.with_suffix('.promisor').read_bytes() == b'original\n', 'lost incoming marker')
    check(primary.exists() and primary.with_suffix('.pack').read_bytes() == data.stdout, 'wrong incoming pack')
    if collision and r.exe == GIT:
        # Git writes its marker beside the first donor, not a new index.
        marked, = set(r.packs.glob('*.promisor')) - {primary.with_suffix('.promisor')}
        check(marked.with_suffix('.idx') in donors, 'wrong collision donor')
        donors = {p: image for p, image in donors.items() if p.stem != marked.stem}
    if donors:
        for path, saved_donor in donors.items():
            check((path.stat().st_ino, path.read_bytes()) == saved_donor, 'protection donor changed')
        if r.name.startswith('index-midx-'):
            r.git('multi-pack-index verify')
    extra, = set(r.packs.glob('*.idx')) - {primary} - donors.keys()
    rows = r.git('show-index', extra.read_bytes()).splitlines()
    check(len(rows) == len(protected) and {row.split()[1] for row in rows} == protected,
          'wrong protected parents')
    check(extra.with_suffix('.promisor').read_bytes() == b'', 'wrong protected marker')
    if r.name.startswith('index-fresh-'):
        check(not loose.exists(), 'fresh leaf left loose')
        r.git(['verify-pack', extra])
        primary_rows = r.git('show-index', primary.read_bytes()).splitlines()
        check({row.split()[1] for row in primary_rows} == {tip, blob}, 'local tree in incoming pack')
    if collision or r.name.startswith('index-empty-'):
        r.git(['verify-pack', extra])
        # After a failed first attempt, the replacement pin may still own
        # the original destination. Reuse the successful retry, not that pin.
        if r.exe != GIT:
            inventory = {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.iterdir()}
            again = r.run(cmd, data.stdout, r.exe)
            check(not again.returncode and again.stdout == receipt, 'protection replay failed')
            check(inventory == {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.iterdir()},
                  'protection replay changed the pack inventory')
    if r.name.startswith('index-zero-'):
        r.git(['verify-pack', extra])
        body = extra.with_suffix('.pack').read_bytes()
        check(len(body) == 12 + len(r.b)//2 and body[8:12] == bytes(4), 'not an empty pack')
        check(int.from_bytes(body[4:8], 'big') == (3 if fail else 2), 'wrong empty pack generation')
    if r.name.startswith('index-delta-'):
        rows = r.git(['verify-pack', '-v', primary]).splitlines()
        bases = {row[0]: row[6] for line in rows if len(row := line.split()) == 7 and row[0] in commits}
        check(bases == dict.fromkeys(commits[:3], commits[3]), 'missing sibling commit deltas')
    if r.name.startswith(('index-outside-', 'index-crossing-')):
        primary_rows = r.git('show-index', primary.read_bytes()).splitlines()
        check({row.split()[1] for row in primary_rows} == {*sent, tree, blob}, 'unsent parent in incoming pack')


@case('index-tag-return-protection')
@case('index-tag-return-incoming')
@case('index-tag-protection')
@case('index-tag-incoming')
def index_tag_promise(r):
    blob = r.git('hash-object -w --stdin', b'tag target')
    r.git('tag -a annotated -m tag ' + blob.decode())
    tag = r.git('rev-parse annotated')
    protected = {blob}
    if r.name.startswith('index-tag-return-'):
        protected.add(tag)
        r.git('tag -a outer -m outer annotated')
        tag = r.git('rev-parse outer')
    pack = r.run('pack-objects --stdout', tag + b'\n' + blob + b'\n')
    pack.check_returncode()
    digest = pack.stdout[-len(tag)//2:].hex()
    primary = r.packs / f'pack-{digest}.idx'
    native = r.exe != GIT
    late = native and r.name.endswith('-incoming')
    saved = []

    def replace():
        check(not primary.exists(), 'published incoming index too early')
        if native:
            pin, = r.packs.glob('*.keep')
            check(pin.with_suffix('.idx').exists() == late, 'wrong protection stage')
            check(pin.with_suffix('.promisor').read_bytes() == b'', 'missing tag protection')
        idx = pin.with_suffix('.idx') if native and not late else primary
        marker = idx.with_suffix('.promisor')
        check(marker.read_bytes() == (b'original\n' if idx == primary else b''), 'wrong marker at gate')
        marker.rename(r.base / 'saved-tag-marker')
        marker.write_bytes(b'peer\n')
        saved.append((marker, marker.stat().st_ino))

    cmd = 'index-pack --stdin --promisor=original --rev-index'
    receipt = b'pack\t' + digest.encode() + b'\n'
    # Git publishes the incoming pack first. For native, stop on either
    # side of protection publication, before the corresponding index link.
    status, _ = r.overlap(cmd, 'after-link .idx' if late else 'after-link .rev', 'branch peer',
                          pause_candidate=True, stdin=pack.stdout, receipt=None if late else replace,
                          next_gate=('.rev', replace) if late else None, success=(not native, True),
                          expected_stdout=b'' if native else receipt)
    marker, inode = saved[0]
    if native:
        check(status == 128 and not primary.exists(), 'accepted replaced promise')
        check(not marker.with_suffix('.idx').exists(), 'indexed replaced marker')
        check(not list(r.packs.glob('*.keep')), 'left failed protection pin')
        prior = {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.iterdir()}
        check(len(list(r.packs.glob('*.idx'))) == int(late), 'wrong published protection count')
        retry = r.run(cmd, pack.stdout, r.exe)
        check(not retry.returncode and retry.stdout == receipt, 'tag retry failed')
        check(all((p.stat().st_ino, p.read_bytes()) == old for p, old in prior.items()), 'retry replaced receipt')
    check(marker.stat().st_ino == inode and marker.read_bytes() == b'peer\n', 'lost peer marker')
    check(primary.exists() and primary.with_suffix('.pack').read_bytes() == pack.stdout, 'changed incoming pack')
    check(primary.with_suffix('.promisor').read_bytes() == (b'peer\n' if marker == primary.with_suffix('.promisor')
                                                          else b'original\n'), 'wrong incoming marker')
    extra, = set(r.packs.glob('*.idx')) - {primary}
    check(extra.with_suffix('.promisor').read_bytes() == b'', 'wrong dependency marker')
    rows = r.git('show-index', extra.read_bytes()).splitlines()
    check(len(rows) == len(protected) and {row.split()[1] for row in rows} == protected,
          'wrong tag protection membership')
    check(not list(r.packs.glob('*.keep')), 'left tag protection pin')


@case('index-promise-lock')
@case('index-promise-peer')
def index_promise(r):
    import fcntl
    oid = r.git('hash-object -w --stdin', b'incoming')
    pack = r.run('pack-objects --stdout', oid + b'\n').stdout
    digest = pack[-len(oid)//2:].hex()
    path = r.packs / f'pack-{digest}.pack'
    marker = path.with_suffix('.promisor')
    index = path.with_suffix('.idx')
    replace = r.name == 'index-promise-peer'
    saved = []

    def intervene():
        if r.exe == GIT:
            return
        check(not index.exists(), 'index visible before publisher finished')
        if replace:
            check(marker.read_bytes() == b'original\n', 'missing promise before index')
            marker.rename(r.base / 'saved-promise')
            marker.write_bytes(b'peer\n')
            saved.append(marker.stat().st_ino)
        else:
            with path.open('rb') as fd:
                try:
                    fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
                except BlockingIOError:
                    return
                raise AssertionError('adopter could publish before promise')

    point = 'after-link .rev' if replace else 'after-link .pack'
    fail = replace and r.exe != GIT
    cmd = 'index-pack --stdin --rev-index --promisor=original'
    status, _ = r.overlap(cmd, 'after-link .idx' if r.exe == GIT else point, 'branch peer',
                          pause_candidate=True, stdin=pack, receipt=intervene, success=(not fail, True),
                          expected_stdout=b'' if fail else b'pack\t' + digest.encode() + b'\n')
    if fail:
        check(status == 128 and not index.exists(), 'published past replaced promise')
        retry = r.run(cmd, pack, r.exe)
        check(not retry.returncode and index.exists(), 'cannot retry with existing marker')
        check(saved == [marker.stat().st_ino] and marker.read_bytes() == b'peer\n', 'lost peer promise')
    else:
        check(marker.read_bytes() == b'original\n' and index.exists(), 'incomplete promised pack')


@case('adopted-pack-before-index')
def adopted_pack_before_index(r):
    oid = r.git('hash-object -w --stdin', b'adopted pack') + b'\n'
    cmd = '-c pack.writeReverseIndex=true pack-objects .git/objects/pack/pack'
    first = r.run(cmd, oid, r.exe)
    first.check_returncode()
    pack = r.packs / f'pack-{first.stdout.decode().strip()}.pack'
    idx, rev = pack.with_suffix('.idx'), pack.with_suffix('.rev')
    idx.unlink()
    rev.unlink()
    replacement = r.base / 'pack-replacement'
    replacement.write_bytes(pack.read_bytes())
    peer = replacement.stat().st_ino

    def replace():
        replacement.replace(pack)

    control = r.exe == GIT
    r.overlap(cmd, 'after-link .idx' if control else 'after-link .rev', 'branch peer',
              pause_candidate=True, stdin=oid, receipt=replace, success=(control, True))
    check(pack.stat().st_ino == peer, 'lost replacement pack')
    check(idx.exists() == control, 'published an index for a different pack generation')
    if not control:
        r.run(cmd, oid, r.exe).check_returncode()
    r.git(['verify-pack', idx])


@case('draft-pack')
@case('draft-keep')
@case('draft-promisor')
@case('draft-rev')
@case('draft-idx')
@case('draft-before-idx')
def pack_draft(r):
    oid = r.git('hash-object -w --stdin', b'private pack draft')
    data = r.run('pack-objects --stdout', oid + b'\n')
    data.check_returncode()
    digest = data.stdout[-len(oid) // 2:].hex()
    stem = r.packs / ('pack-' + digest)
    before_index = r.name == 'draft-before-idx'
    suffix = '.pack' if before_index else '.' + r.name.removeprefix('draft-')
    cmd = 'index-pack --stdin --rev-index --keep=protect --promisor=origin'
    peer = {}

    def image(path):
        return path.stat().st_ino, path.read_bytes()

    def replace():
        public = stem.with_suffix(suffix)
        if r.exe == GIT:
            # Git creates its markers directly and has no matching private draft.
            path = r.packs / 'peer-draft'
        else:
            drafts = r.packs.glob('tmp_fori_*')
            if before_index:
                path, = [p for p in drafts if p.read_bytes().startswith(b'\xfftOc')]
            else:
                path, = [p for p in drafts if p.samefile(public)]
            if suffix != '.keep':
                peer[public] = image(public)
        # Do not publish a substituted index or remove an identical peer inode.
        tmp = r.base / 'replacement'
        tmp.write_bytes(b'peer' if before_index else public.read_bytes())
        tmp.replace(path)
        peer[path] = image(path)

    point = 'after-link ' + ('.idx' if r.exe == GIT else suffix)
    receipt = b'keep\t' + digest.encode() + b'\n'
    status = r.overlap(cmd, point, 'branch peer', pause_candidate=True, stdin=data.stdout, receipt=replace,
                       success=(r.exe == GIT, True), expected_stdout=receipt if r.exe == GIT else b'')
    check(status == (0 if r.exe == GIT else 128, 0), status)
    check(all(image(p) == prior for p, prior in peer.items()), 'replaced draft or published file lost')
    if r.exe != GIT:
        check(stem.with_suffix('.idx').exists() == (suffix == '.idx'), 'published past cleanup failure')
        retry = r.run(cmd, data.stdout, r.exe)
        check(not retry.returncode and retry.stdout == receipt, retry)
        check(all(image(p) == prior for p, prior in peer.items()), 'retry changed peer receipt')
    check(stem.with_suffix('.keep').read_bytes() == b'protect\n', 'missing final keep')
    check(stem.with_suffix('.promisor').read_bytes() == b'origin\n', 'missing final marker')
    check(r.oid('peer') == r.b, 'lost peer branch')
    r.git(['verify-pack', stem.with_suffix('.idx')])


@case('promisor-split-marker')
@case('promisor-split-keep')
@case('promisor-split-late')
@case('promisor-split-source')
def promisor_split(r):
    r.git('repack -adn')
    expected = set()
    sources = {}
    for i in range(3):
        rows = [r.git('hash-object -w --stdin', data) for data in
                (hashlib.shake_256(bytes([i])).digest(360000), f'marked {i}'.encode())]
        expected.update(rows)
        digest = r.git('pack-objects .git/objects/pack/pack', b'\n'.join(rows) + b'\n').decode()
        marker = r.packs / f'pack-{digest}.promisor'
        marker.write_bytes(rows[0] + b'\n')
        sources[marker] = {p: (p.stat().st_ino, p.read_bytes()) for p in r.packs.glob(marker.stem + '.*')}
    r.git('prune-packed')
    r.git('config remote.origin.promisor true')
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    cmd = 'repack -dnq --geometric=2 --max-pack-size=1m'
    late = r.name == 'promisor-split-late'
    source_edit = r.name == 'promisor-split-source'
    saved = []

    def intervene():
        outputs = sorted(set(r.packs.glob('*.promisor')) - sources.keys())
        check(len(outputs) >= 2, 'missing marked split')
        check(all(p.with_suffix('.keep').exists() and p.with_suffix('.idx').exists() for p in outputs),
              'unprotected marked split')
        path = next(iter(sources)) if source_edit else outputs[0]
        if r.name == 'promisor-split-keep':
            path = path.with_suffix('.keep')
        peer = r.base / 'peer-replacement'
        peer.write_bytes(path.read_bytes())
        peer.replace(path)
        saved.append((path, path.stat().st_ino, path.read_bytes()))
        r.refusal = r.snapshot()

    if r.exe == GIT:
        r.overlap(cmd, 'after-rename .idx', 'branch peer', pause_candidate=True)
    elif late:
        r.overlap(cmd, 'after-rename .idx-retiring', 'branch peer', pause_candidate=True, receipt=intervene,
                  success=(False, True), expected_status=128)
    else:
        r.overlap(cmd, 'after-link .idx', 'branch peer', pause_candidate=True, next_gate=('.idx', intervene),
                  success=(source_edit, True), expected_status=0 if source_edit else 128)
    markers = set(r.packs.glob('*.promisor'))
    if r.exe != GIT:
        (peer, ino, body), = saved
        check((peer.stat().st_ino, peer.read_bytes()) == (ino, body), 'peer file replaced')
        check(set(r.packs.glob('*.keep')) == ({peer} if peer.suffix == '.keep' else set()), 'wrong keep set')
        disputed = {peer} if source_edit else set(sources)
        check(markers.intersection(sources) == disputed, 'wrong marked retirement')
        # An index set aside before the change was noticed is back beside its pack.
        for marker in disputed:
            for p, old in sources[marker].items():
                if p != peer:
                    check((p.stat().st_ino, p.read_bytes()) == old, 'retired past changed marker')
        markers -= disputed
    check(len(markers) > 1, 'missing marked replacements')
    rows = []
    for marker in markers:
        idx = marker.with_suffix('.idx')
        r.git(['verify-pack', idx])
        rows.extend(line.split()[1] for line in r.git('show-index', idx.read_bytes()).splitlines())
    check(sorted(rows) == sorted(expected), 'incomplete marked union')
    r.git('fsck --strict --full')


@case('promisor-after-index')
@case('promisor-after-pack')
@case('promisor-source-marker')
@case('promisor-source-keep')
@case('promisor-output-marker')
def promisor_retirement(r):
    r.git('repack -adn')
    sources = []
    for data in (b'left', b'right'):
        oid = r.git('hash-object -w --stdin', data)
        digest = r.git('pack-objects .git/objects/pack/pack', oid + b'\n').decode()
        marker = r.packs / f'pack-{digest}.promisor'
        marker.touch()
        sources.append(marker)
    r.git('prune-packed')
    r.git('config remote.origin.promisor true')
    r.env['GIT_NO_LAZY_FETCH'] = '1'
    saved = []
    output = r.name == 'promisor-output-marker'
    removed = {'promisor-after-index': '.idx', 'promisor-after-pack': '.pack'}.get(r.name)

    def intervene():
        if r.exe == GIT:
            return
        new, = set(r.packs.glob('*.promisor')) - set(sources)
        check(new.with_suffix('.idx').exists() and new.with_suffix('.keep').exists(), 'unprotected output')
        path = new if output else sources[0]
        if removed:
            path, = [p for p in sources if not p.with_suffix(removed).exists()]
        if r.name == 'promisor-source-keep':
            path = path.with_suffix('.keep')
            path.write_bytes(b'peer')
        else:
            path.rename(r.base / 'previous-marker')
            path.touch()
        saved.append((path, path.stat().st_ino, path.read_bytes()))

    point = 'after-rename .idx' if r.exe == GIT else 'after-link .idx'
    if removed and r.exe != GIT:
        point = 'after-rename .idx-retiring' if removed == '.idx' else 'after-unlink ' + removed
    r.overlap('repack --geometric=2 -d', point, 'branch peer', pause_candidate=True,
              receipt=intervene, success=(r.exe == GIT or not output, True))
    if r.exe != GIT:
        (path, inode, data), = saved
        check(path.stat().st_ino == inode and path.read_bytes() == data, 'lost peer marker')
        if removed:
            check(path.with_suffix('.pack').exists() == (removed == '.idx'), 'retired past the changed marker')
        else:
            for marker in sources if output else sources[:1]:
                check(marker.exists() and marker.with_suffix('.pack').exists(), 'lost protected source')
                r.git('verify-pack ' + str(marker.with_suffix('.idx')))
    check(r.oid('peer') == r.oid(), 'lost peer ref')


@case('repack-limit-pin')
@case('repack-limit-midx')
def repack_limit(r):
    r.git('repack -ad')
    old, = r.packs.glob('*.idx')
    for name in ('left', 'right'):
        (r.root / name).write_bytes(hashlib.shake_256(name.encode()).digest(1 << 19))
    r.git('add left right')
    r.git('commit -qm split')
    before = r.git('rev-list --objects --no-object-names HEAD').splitlines()
    saved = []
    peer_index = r.name == 'repack-limit-midx'

    def inspect():
        # Git has already staged later parts under .tmp-* names.
        indexes = set(r.packs.glob('pack-*.idx')) - {old}
        check(len(indexes) == 1, sorted(p.name for p in indexes))
        first, = indexes
        if r.exe != GIT:
            check(first.with_suffix('.keep').exists(), 'first split part not pinned')
        if peer_index:
            path = r.packs / 'multi-pack-index'
            r.git('multi-pack-index verify')
        else:
            path = first.with_suffix('.keep')
            path.write_bytes(b'peer\n')
        saved.append((path, path.stat().st_ino, path.read_bytes()))

    point = 'after-rename .idx' if r.exe == GIT else 'after-link .idx'
    r.overlap('repack -ad --max-pack-size=1m', point, 'multi-pack-index write' if peer_index else 'branch peer',
              pause_candidate=True, receipt=inspect)
    (path, inode, data), = saved
    if not peer_index or r.exe != GIT:
        check(path.stat().st_ino == inode and path.read_bytes() == data, 'lost split peer change')
    if peer_index and r.exe != GIT:
        check(old.exists(), 'retired a newly indexed source')
        r.git('multi-pack-index verify')
    check(not list(r.packs.glob('.tmp-*')), 'left staged split parts')
    parts = set(r.packs.glob('pack-*.idx')) - {old}
    check(len(parts) > 1, 'expected split replacements')
    for part in parts:
        r.git('verify-pack ' + str(part))
        check(part.with_suffix('.pack').stat().st_size <= 1 << 20, 'oversized split output')
    check(set(r.packs.glob('*.keep')) == (set() if peer_index else {path}), 'leaked split pins')
    check(before == r.git('rev-list --objects --no-object-names HEAD').splitlines(), 'lost split objects')
    r.git('fsck --strict --full')


@case('repack-pin-edit')
def repack_pin_edit(r):
    r.git('repack -ad')
    old, = r.packs.glob('*.idx')
    r.commit('three')
    def edit_pin():
        new, = set(r.packs.glob('*.idx')) - {old}
        pin = new.with_suffix('.keep')
        if r.exe != GIT:
            check(pin.exists(), 'missing replacement pin')
        data = b'x' * (pin.stat().st_size if pin.exists() else 8)
        pin.write_bytes(data)
        saved.append((pin, pin.stat().st_ino, data))
    saved = []
    point = 'after-rename .idx' if r.exe == GIT else 'after-link .idx'
    r.overlap('repack -ad', point, 'branch peer', pause_candidate=True, receipt=edit_pin)
    (pin, inode, data), = saved
    check(pin.exists() and pin.stat().st_ino == inode and pin.read_bytes() == data, 'lost edited peer keep')


@case('import-pin')
@case('import-pin-peer')
@case('import-pin-edit')
def import_pin(r):
    r.git('repack -ad')
    source, = r.packs.glob('*.idx')
    pin = source.with_suffix('.keep')
    conflict = r.name in ('import-pin-peer', 'import-pin-edit') and r.exe != GIT
    data = (b'commit refs/heads/imported\ncommitter A <a@b> 1750000000 +0000\ndata 1\nx\n'
            b'M 644 inline duplicate\ndata 4\ntwo\n\n\n')
    def inspect():
        if r.exe != GIT:
            check(pin.exists(), 'reuse without source pin')
            if conflict:
                if r.name == 'import-pin-peer':
                    pin.rename(r.base / 'old-keep')
                pin.write_bytes(b'peer')
                r.refusal = r.snapshot()
    point = 'rename refs/heads/imported' if r.exe == GIT else 'after-link .idx'
    r.overlap('-c fastimport.unpacklimit=0 fast-import', point, 'branch peer', pause_candidate=True,
              stdin=data, receipt=inspect, success=(not conflict, True))
    if conflict:
        check(pin.read_bytes() == b'peer' and r.run('rev-parse --verify refs/heads/imported').returncode,
              'lost peer marker or published without pin')
    else:
        check(not pin.exists() and r.git('show imported:duplicate') == b'two', 'pin leak or missing blob')


@case('prune-temp')
@case('gc-temp')
def gc_temp(r):
    root = r.dot / 'objects'
    stale = root / 'tmp_abandoned'
    replaced = root / 'tmp_replaced'
    abandoned = root / 'tmp_objdir-fori-2147483646-1'
    recent = root / 'tmp_objdir-fori-2147483646-2'
    changed = root / 'tmp_objdir-fori-2147483646-3'
    outside = r.base / 'outside'
    outside.mkdir()
    (outside / 'keep').write_bytes(b'safe')
    link = root / 'tmp_objdir-fori-2147483646-4'
    link.symlink_to(outside)
    for directory in (abandoned, recent, changed):
        directory.mkdir()
        (directory / 'stage').write_bytes(b'writer')
        os.utime(directory / 'stage', (1000000000, 1000000000))
    (abandoned / 'nested').mkdir()
    (abandoned / 'nested/link').symlink_to(outside)
    for path in (abandoned, changed, link):
        os.utime(path, (1000000000, 1000000000), follow_symlinks=False)
    for path in (stale, replaced):
        path.write_bytes(b'old')
        os.utime(path, (1000000000, 1000000000))

    def writer():
        new = r.base / 'new'
        new.write_bytes(b'live')
        new.replace(replaced)
        changed.rename(r.base / 'away')
        changed.mkdir()
        (changed / 'stage').write_bytes(b'new')
        if r.exe != GIT:
            os.utime(replaced, (1000000000, 1000000000))

    if r.name == 'prune-temp':
        oid = r.git('hash-object -w --stdin', b'expired').decode()
        old = root / oid[:2] / oid[2:]
        os.utime(old, (1000000000, 1000000000))
        cmd, point = 'prune --expire 1.day', 'unlink ' + oid[2:]
        dry = r.run(cmd + ' -n', exe=r.exe)
        check(not dry.returncode and b'tmp_abandoned' in dry.stdout and stale.exists(), 'bad dry-run')
        check(abandoned.name.encode() in dry.stdout and abandoned.is_dir(), 'bad directory dry-run')
    else:
        cmd, point = 'gc --no-detach', 'after-create gc.pid.lock'
    r.overlap(cmd, point, 'branch concurrent', pause_candidate=True, receipt=writer)
    check(not stale.exists() and replaced.read_bytes() == b'live', 'wrong temporary file removed')
    check(not abandoned.exists() and (outside / 'keep').read_bytes() == b'safe', 'unsafe directory cleanup')
    check((recent / 'stage').read_bytes() == b'writer' and (changed / 'stage').read_bytes() == b'new',
          'removed young or replaced directory')
    if r.exe != GIT:
        check(link.is_symlink(), 'followed or removed staging symlink')


@case('gc-loose-writer')
def gc_loose_writer(r):
    data = b'writer in progress'
    oid = r.git('hash-object --stdin', data).decode()
    r.overlap('hash-object -w --stdin', 'link ' + oid[2:], 'gc --no-detach', stdin=data)
    check(r.git('cat-file blob ' + oid) == data, 'lost concurrent loose publication')


@case('gc-worktree-lock')
def gc_worktree_lock(r):
    r.git('worktree add --detach ../linked HEAD')
    shutil.rmtree(r.base / 'linked')
    admin = r.dot / 'worktrees/linked'
    def lock():
        (admin / 'locked').write_text('peer')
    r.overlap('-c gc.worktreePruneExpire=now gc --no-detach', 'after-create gc.pid.lock',
              'rev-parse HEAD', pause_candidate=True, receipt=lock)
    check((admin / 'locked').read_text() == 'peer', 'removed peer-locked registration')


@case('gc-rerere')
@case('scheduled-rerere')
def scheduled_rerere(r):
    entry = r.dot / 'rr-cache' / ('1' * len(r.a)) / 'preimage'
    entry.parent.mkdir(parents=True)
    entry.write_bytes(b'unresolved')
    os.utime(entry, (1000000000, 1000000000))
    cmd = 'gc --no-detach' if r.name == 'gc-rerere' else '-c maintenance.strategy=geometric maintenance run --schedule=weekly'
    r.overlap(cmd, 'after-create MERGE_RR.lock', 'rerere gc --skip-locked', pause_candidate=True,
              held=['MERGE_RR.lock'], receipt=lambda: check(entry.exists(), 'peer ignored lock'))
    check(not entry.exists(), 'scheduled rerere did not run')


@case('filtered-repack')
def filtered_repack(r):
    r.git('repack -ad')
    old = r.oid('HEAD:one')
    (r.root / 'one').write_text('new\n')
    r.git('commit -qam changed')
    r.git('repack -ad')
    before = r.git('cat-file --batch-all-objects --batch-check')
    point = 'after-rename .idx' if r.exe == GIT else 'after-link .idx'
    r.overlap('repack -ad --filter=blob:none', point, 'update-ref refs/tags/late ' + old, pause_candidate=True)
    check(r.git('cat-file blob refs/tags/late') == b'one', 'lost late blob reference')
    check(r.git('cat-file --batch-all-objects --batch-check') == before, 'filtered repack lost objects')
    check(len(list(r.packs.glob('*.pack'))) == 2, 'expected two pack outputs')


@case('cruft-late-new')
@case('cruft-late-reused')
def late_cruft_age(r):
    data = b'single'
    oid = r.git('hash-object -w --stdin', data).decode()
    path = r.dot / 'objects' / oid[:2] / oid[2:]
    old = int(time.time()) - 25 * 86400
    os.utime(path, (old, old))
    if r.name.endswith('reused'):
        raw = path.read_bytes()
        r.git('repack --cruft -dn')
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(raw)
        os.utime(path, (old, old))
    start = int(time.time())

    def fresh():
        check(path.stat().st_mtime >= start, 'peer did not freshen the loose copy')
        if r.exe != GIT:
            table, = r.packs.glob('*.mtimes')
            check(int.from_bytes(table.read_bytes()[12:16], 'big') == old, 'expected old published row')

    if r.exe == GIT:
        cmd, point = 'gc --no-detach --prune=never', 'after-create gc.pid.lock'
    else:
        cmd, point = 'repack --cruft -d', 'unlink-or-info ' + path.relative_to(r.dot).as_posix()
    r.overlap(cmd, point, 'hash-object -w --stdin', pause_candidate=True, other_input=data, receipt=fresh)
    if r.exe != GIT:
        check(path.exists() and path.stat().st_mtime >= start, 'lost late freshening')
    r.git('gc --no-detach')
    check(r.git('cat-file blob ' + oid) == data, 'lost blob after default GC')


@case('cruft-peer')
@case('cruft-fresh')
@case('cruft-publish')
def cruft_age(r):
    data = b'single'
    oid = r.git('hash-object -w --stdin', data).decode()
    loose = r.dot / 'objects' / oid[:2] / oid[2:]
    raw = loose.read_bytes()
    now = int(time.time())
    old = now - 25 * 86400
    peer = r.name != 'cruft-fresh'
    publish = r.name == 'cruft-publish'
    if publish:
        # Reuse an ordinary pack so no new-pack keep excludes the peer.
        checksum = r.git('pack-objects .git/objects/pack/pack', oid.encode() + b'\n').decode()
        ordinary = r.packs / f'pack-{checksum}.pack'
        os.utime(ordinary, (old, old))
    else:
        age = now - 40 * 86400 if peer else old
        os.utime(loose, (age, age))
        r.git('repack --cruft -dn')
        check(not loose.exists(), 'loose fixture survived setup')
        loose.parent.mkdir(exist_ok=True)
        loose.write_bytes(raw)
    os.utime(loose, (old, old))
    if r.name == 'cruft-peer' and r.exe != GIT:
        # A singleton cannot be reordered. Require a different physical pack,
        # not an in-place change of the old age table.
        path, = r.packs.glob('*.mtimes')
        with path.open('rb') as pinned:
            before = pinned.read()
            r.run('repack --cruft -dn', exe=r.exe).check_returncode()
            pinned.seek(0)
            check(pinned.read() == before and loose.exists(), 'overwrote old ages or lost loose copy')
        new, = r.packs.glob('*.mtimes')
        check(new != path and not path.with_suffix('.pack').exists(), 'old cruft pack not retired')
        check(int.from_bytes(new.read_bytes()[12:16], 'big') == old, 'wrong merged age')
    receipt = []

    def freshened():
        # At the link gate Git already sees the new ordinary pack, so it
        # can freshen that instead. Verify the resulting row below.
        if publish:
            check(ordinary.stat().st_mtime >= now, 'Git did not freshen ordinary pack')
        else:
            check(loose.stat().st_mtime >= now, 'Git did not freshen loose object')
        if peer:
            r.git('repack --cruft -dn')
            sidecar, = r.packs.glob('*.mtimes')
            check(not loose.exists(), 'peer did not remove duplicate')
            check(int.from_bytes(sidecar.read_bytes()[12:16], 'big') >= now, 'peer age not advanced')
            receipt.append((sidecar, sidecar.read_bytes()))

    # Git takes gc.pid.lock before planning. Stop fori after planning or
    # directly at create-new publication, where a peer can win the name.
    point = 'link .mtimes' if publish and r.exe != GIT else 'after-create gc.pid.lock'
    cmd = 'repack --cruft -dn' if point == 'link .mtimes' else 'gc --no-detach --prune=never'
    r.overlap(cmd, point, 'hash-object -w --stdin', pause_candidate=True, other_input=data,
              receipt=freshened, success=(r.exe == GIT or not publish, True))
    check((r.base / 'hit').is_dir(), 'missing stop at ' + point)
    if peer:
        (path, expected), = receipt
        check(path.read_bytes() == expected, 'overwrote newer peer ages')
    elif r.exe != GIT:
        check(loose.exists() and loose.stat().st_mtime >= now, 'removed fresh loose copy against older cruft row')
        r.run('prune-packed', exe=r.exe).check_returncode()
        check(loose.exists(), 'standalone duplicate pruning lost fresh age')
    r.git('gc --no-detach')
    check(r.git('cat-file blob ' + oid) == data, 'lost fresh object on next Git GC')
    r.detail.append(point + ':survived')


@case('server-refs')
@case('retire')
@case('retire-chain')
@case('retire-promisor')
def repack(r):
    r.git('repack -ad')
    old = next(r.packs.glob('*.pack'))
    r.commit('three')
    peer = {'server-refs': 'branch late', 'retire': 'multi-pack-index write',
            'retire-chain': 'multi-pack-index write --incremental',
            'retire-promisor': 'index-pack --stdin --promisor'}[r.name]
    point = 'after-rename .idx' if r.exe == GIT else 'after-link .idx'
    r.overlap('repack -ad', point, peer, pause_candidate=True,
              other_input=old.read_bytes() if r.name == 'retire-promisor' else b'')
    if r.name == 'server-refs':
        r.expect((r.oid('late') + '\trefs/heads/late').encode() in (r.dot / 'info/refs').read_bytes(),
                 'missing late ref from server info')
    advertised = (r.dot / 'objects/info/packs').read_text().splitlines()
    names = {line[2:] for line in advertised if line}
    live = {p.name for p in r.packs.glob('*.pack')}
    r.expect(names <= live, 'advertised retired pack')
    if r.exe != GIT:
        r.expect(names == live, 'installed pack not advertised')


@case('midx-alias-peer')
def midx_alias_peer(r):
    r.git('repack -adn')
    original, = r.packs.glob('*.pack')
    original.with_suffix('.keep').write_bytes(b'peer\n')
    r.git('multi-pack-index write')
    alias = original.with_name(original.name.replace('pack-', 'loose-', 1))
    for ext in ('.pack', '.idx'):
        shutil.copyfile(original.with_suffix(ext), alias.with_suffix(ext))
    r.commit('three')
    midx = r.packs / 'multi-pack-index'
    saved = []

    def capture():
        r.git('multi-pack-index verify')
        saved.append((midx.stat().st_ino, midx.read_bytes()))

    point = 'after-rename .idx' if r.exe == GIT else 'after-link .idx'
    r.overlap('repack -adn', point, 'multi-pack-index write --preferred-pack=' + alias.name,
              pause_candidate=True, receipt=capture)
    check(original.with_suffix('.keep').read_bytes() == b'peer\n', 'lost original keep')
    if r.exe != GIT:
        check(alias.exists() and alias.with_suffix('.idx').exists(), 'retired newly indexed alias')
        check(saved == [(midx.stat().st_ino, midx.read_bytes())], 'lost peer MIDX')
        r.git('multi-pack-index verify')


@case('info-packs')
def info_packs(r):
    r.git('repack -adn')
    r.overlap('update-server-info', 'rename objects/info/packs', 'update-server-info')
    for p in r.packs.glob('*.pack'):
        r.expect('P ' + p.name in (r.dot / 'objects/info/packs').read_text().splitlines(), 'missing advertised pack')


@case('prune')
@case('prune-packed')
@case('prune-packed-dry')
def prune(r):
    blob = r.git('hash-object -w --stdin', b'receipt').decode()
    path = 'objects/' + blob[:2] + '/' + blob[2:]
    if r.name.startswith('prune-packed'):
        r.git('pack-objects .git/objects/pack/pack', (blob + '\n').encode())
        # The duplicate must be old enough for both collectors to unlink.
        os.utime(r.dot / path, (1000000000, 1000000000))
        if r.name.endswith('-dry'):
            loose = r.dot / path
            before = loose.stat().st_ino, loose.read_bytes()
            result = r.run('prune-packed -n', exe=r.exe)
            result.check_returncode()
            check(result.stdout == f'rm -f .git/{path}\n'.encode(), result.stdout)
            check((loose.stat().st_ino, loose.read_bytes()) == before, 'dry run removed a loose object')
        else:
            r.overlap('prune-packed', 'unlink ' + path, 'repack -ad --keep-unreachable', pause_candidate=True)
    else:
        # fori unlinks the copy it moved aside, whose name ends the same way.
        r.overlap('prune --expire=now', 'after-unlink ' + blob[2:], 'hash-object -w --stdin',
                  pause_candidate=True, other_input=b'receipt')
    r.expect(r.git('cat-file blob ' + blob) == b'receipt', 'LOST blob ' + blob)


@case('prune-shallow')
@case('prune-shallow-peer')
@case('prune-promisor')
def prune_boundary(r):
    partial = r.name == 'prune-promisor'
    if partial:
        r.git('repack -ad')
        r.git('config remote.origin.promisor true')
        pack, = r.packs.glob('*.pack')
        pack.with_suffix('.promisor').touch()
    oid = r.git('commit-tree HEAD^{tree}', b'orphan').decode()
    shallow = r.dot / 'shallow'
    if not partial:
        shallow.write_text(oid + '\n')
    cmd = 'prune --expire=now' + (' --exclude-promisor-objects' if partial else '')
    check(oid.encode() in r.run(cmd + ' -n', exe=r.exe).stdout, 'dry run omitted orphan')
    replace = r.name == 'prune-shallow-peer' and r.exe != GIT

    def peer():
        if replace:
            new = r.base / 'new'
            new.write_text(r.b + '\n')
            new.replace(shallow)

    r.overlap(cmd, 'after-unlink ' + oid[2:], 'branch peer', pause_candidate=True, receipt=peer)
    check(r.run('cat-file -e ' + oid).returncode, 'orphan survived')
    if replace:
        check(shallow.read_text().strip() == r.b, 'removed a peer boundary')
        shallow.unlink()
    else:
        check(not shallow.exists(), 'stale shallow file')


@case('receipt-prune')
@case('receipt-loosen')
@case('receipt-cruft')
def acknowledged(r):
    data = b'acknowledged'
    oid = r.git('hash-object --stdin', data).decode()
    if r.name == 'receipt-prune':
        r.git('hash-object -w --stdin', data)
        path = 'objects/' + oid[:2] + '/' + oid[2:]
        os.utime(r.dot / path, (1000000000, 1000000000))
        cmd, point = 'prune --expire=now', 'after-unlink ' + oid[2:]
    else:
        old = r.git('hash-object -w --stdin', b'old garbage').decode()
        os.utime(r.dot / 'objects' / old[:2] / old[2:], (1000000000, 1000000000))
        r.git('repack --cruft -d')
        check(list(r.packs.glob('*.mtimes')), 'missing cruft fixture')
        r.commit('later')
        cmd = 'repack -Ad' if r.name == 'receipt-loosen' else 'repack -d --cruft --cruft-expiration=now'
        point = 'after-rename .idx'

    def publish():
        r.run('update-ref refs/tags/receipt ' + oid, exe=r.exe).check_returncode()
        check(r.git('cat-file blob refs/tags/receipt') == data, 'missing receipt at gate')

    r.overlap(cmd, point, 'hash-object -w --stdin', other_input=data, receipt=publish)
    check(r.oid('refs/tags/receipt') == oid, 'receipt changed')
    check(r.git('cat-file blob refs/tags/receipt') == data, 'lost receipt')
    if r.name == 'receipt-cruft':
        check(r.run('cat-file -e ' + old).returncode != 0, 'old cruft was not expired')


@case('gc-retire-sequencer')
@case('gc-retire-shallow')
@case('gc-retire-linked')
@case('gc-retire-between')
def gc_late_retention(r):
    r.git('config gc.pruneExpire never')
    r.git('repack -adn')
    r.commit('later')
    r.git('repack -dn')
    r.git('multi-pack-index write')
    marker = r.dot / 'sequencer'
    if r.name == 'gc-retire-linked':
        r.git('worktree add -q --detach ../linked')
        marker = r.dot / 'worktrees/linked/rebase-merge'
    elif r.name == 'gc-retire-shallow':
        marker = r.dot / 'shallow'
    old = list(r.packs.glob('*.idx'))
    check(len(old) == 2, 'expected two packs')
    paths = old + [p.with_suffix('.pack') for p in old] + [r.packs / 'multi-pack-index']
    saved = {p: (p.stat().st_ino, p.read_bytes()) for p in paths}

    between = r.name == 'gc-retire-between'

    def protect():
        if between and r.exe != GIT:
            remaining, = [p for p in old if p.exists()]
            for path in list(saved):
                if path.stem != remaining.stem:
                    del saved[path]
        if marker.name == 'shallow':
            marker.write_text(r.a + '\n')
        else:
            marker.mkdir()

    control = r.exe == GIT
    point = 'after-rename .idx' if control else 'after-link .idx'
    status, _ = r.overlap('gc --quiet --no-detach', 'after-rename .idx-retiring' if between and not control else point,
                          'branch peer', pause_candidate=True, receipt=protect, success=(control, True))
    r.expect(marker.exists(), 'late protection removed')
    if not control:
        r.expect(status == 128, 'GC did not refuse late retention')
        for path, identity in saved.items():
            r.expect(path.exists() and (path.stat().st_ino, path.read_bytes()) == identity,
                     'retired protected input: ' + path.name)
    if marker.is_dir():
        marker.rmdir()
    else:
        marker.unlink()
    r.git('multi-pack-index verify')


@case('gc-roots')
def gc_roots(r):
    oid = r.git('hash-object -w --stdin', b'late-root').decode()
    r.overlap('gc --prune=now --quiet', 'create gc.pid.lock', 'update-ref refs/tags/live ' + oid,
              pause_candidate=True)
    r.expect(r.git('cat-file blob refs/tags/live') == b'late-root', 'LOST newly rooted blob')


@case('clone')
def clone(r):
    r.git('repack -ad')
    r.overlap('clone --local -q . ../copy', 'after-link .pack', 'branch late', pause_candidate=True)
    clone = r.snapshot(r.base / 'copy')
    r.expect(clone['HEAD'] == (r.b + '\n').encode(), 'wrong clone tip')
    r.extra['copy'] = clone


@case('append')
@case('append-before')
def append(r):
    r.git('branch earlier ' + r.a)
    first = 'fetch --append . earlier'
    second = 'fetch --append . main'
    before = r.name == 'append-before'
    r.overlap(first, 'append FETCH_HEAD', second, pause_candidate=before)
    lines = (r.dot / 'FETCH_HEAD').read_bytes().splitlines()
    r.extra['FETCH_HEAD'] = sorted(line.split(b'\t')[0] for line in lines)
    r.expect(r.extra['FETCH_HEAD'] == sorted([r.a.encode(), r.b.encode()]),
             f'LOST append: {r.extra["FETCH_HEAD"]}')


@case('shallow')
@case('shallow-before')
@case('promisor')
def fetch(r):
    remote = r.base / 'source'
    r.git('clone -q . ../source')
    (remote / 'three').write_text('three')
    r.git('add three', cwd=remote)
    r.git('commit -qm three', cwd=remote)
    new = r.git('rev-parse HEAD', cwd=remote)
    r.git('config uploadpack.allowFilter true', cwd=remote)
    r.git(['remote', 'add', 'origin', str(remote)])
    if r.name == 'promisor':
        r.overlap('fetch --filter=blob:none origin', 'link .idx', 'count-objects -v', pause_candidate=True)
        markers = list(r.packs.glob('*.promisor'))
        r.expect(markers and all(p.with_suffix('.idx').exists() for p in markers), 'missing promisor set')
    else:
        before = r.name == 'shallow-before'
        r.overlap('fetch --depth=1 origin', 'create shallow.lock' if before else 'rename /shallow',
                  'fetch --depth=2 origin', pause_candidate=before, held=[] if before else ['shallow.lock'],
                  success=(None, True) if before else (True, False))
        r.extra['shallow'] = (r.dot / 'shallow').read_bytes()
    r.expect(r.oid('origin/main').encode() == new, 'LOST fetch tip')
    r.extra['fetch'] = (r.dot / 'FETCH_HEAD').read_bytes().replace(str(remote).encode(), b'SOURCE')


@case('worktree-init')
@case('worktree-lock')
@case('worktree-move')
def worktree(r):
    add = 'worktree add --detach ../linked HEAD'
    path = 'worktrees/linked/locked'
    root = r.base / 'linked'
    if r.name == 'worktree-init':
        r.overlap(add, 'after-create ' + path, 'worktree prune', held=[path])
    else:
        r.git(add)
        if r.name == 'worktree-lock':
            r.overlap('worktree lock --reason saving ../linked', 'after-create ' + path,
                      'worktree remove ../linked', held=[path], success=(True, False))
            r.extra['locked'] = (r.dot / path).read_bytes()
        else:
            (root / 'one').write_text('changed')
            oid = r.git('hash-object one', cwd=root)
            gate = 'rename moved' if r.exe == GIT else 'before-exclusive moved'
            r.overlap('worktree move ../linked ../moved', gate, '-C ../linked add one', pause_candidate=True)
            root = r.base / 'moved'
            r.expect(r.git('rev-parse :one', cwd=root) == oid, 'LOST linked index')
    r.extra['linked'] = r.snapshot(root)


@case('merge')
@case('rebase')
@case('am')
def journal(r):
    if r.name == 'am':
        data = r.run('format-patch -1 --stdout').stdout
        r.git('reset --hard HEAD~')
        first, peer, state = 'am', 'am', 'rebase-apply'
    else:
        data = b''
        r.git('switch -qc side HEAD~')
        r.commit('other')
        r.git('switch -q main')
        if r.name == 'merge':
            r.git('merge --no-commit side')
            first, peer, state = 'commit -qm merged', 'merge side', 'MERGE_HEAD'
        else:
            first, peer, state = 'rebase side', 'rebase side', 'rebase-merge'
    r.overlap(first, 'rename refs/heads/main', peer, stdin=data, other_input=data,
              held=[state, 'refs/heads/main.lock'], success=(True, False))
    r.expect(not (r.dot / state).exists(), 'owner did not finish ' + state)
    r.extra['state'] = sorted(p.name for p in r.dot.iterdir() if p.name.startswith(('MERGE_', 'rebase-')))


def check_output(r):
    out = r.root / 'out'
    if r.name in ('init', 'init-db'):
        r.extra['child'] = r.git('symbolic-ref HEAD', cwd=out / 'child')
        r.git('fsck --full --strict', cwd=out / 'child')
    elif r.name == 'bundle':
        r.git('bundle verify out/head.bundle')
        r.extra['heads'] = r.git('bundle list-heads out/head.bundle')
    elif r.name == 'unpack-file':
        path, = r.root.glob('.merge_file_*')
        r.extra['unpacked'] = path.read_bytes()
    elif r.name == 'diagnose':
        import zipfile
        path, = out.iterdir()
        with zipfile.ZipFile(path) as archive:
            r.expect(archive.testzip() is None, 'bad diagnostic archive')
            r.extra['diagnostics'] = sorted(archive.namelist())
    elif r.name == 'bugreport':
        path, = out.iterdir()
        r.expect(path.stat().st_size > 0, 'empty report')
        r.extra['report'] = path.name
    else:
        r.extra['files'] = {p.name: p.read_bytes() for p in out.iterdir()}
        r.expect(bool(r.extra['files']), 'missing output')


def effect(r):
    with writers.fixture(r, r.name) as (cmd, data):
        run_effect(r, cmd, data)


def run_effect(r, cmd, data):
    name = r.name
    if name in ('remote-http', 'remote-https', 'http-fetch'):
        r.overlap('branch peer HEAD', 'rename refs/heads/peer', cmd,
                  held=['refs/heads/peer.lock'], other_input=data)
        r.expect(r.oid('peer') == r.b, 'lost peer tip')
        if name == 'http-fetch':
            writers.check_publication(r, name)
        else:
            r.expect((r.root / 'received').read_bytes() == r.expected_resource, 'wrong download')
    elif name in writers.TRANSFER_WRITERS:
        tip = r.oid()
        if name == 'backfill':
            r.env.pop('GIT_NO_LAZY_FETCH')
        r.overlap('branch peer HEAD', 'rename refs/heads/peer', cmd, held=['refs/heads/peer.lock'])
        r.env['GIT_NO_LAZY_FETCH'] = '1'
        r.expect(r.oid('peer') == tip, 'lost peer tip')
        if name in ('push', 'send-pack'):
            source = r.base / 'source'
            r.expect(r.git('rev-parse published', cwd=source).decode() == tip, 'missing published tip')
            r.extra['source'] = r.snapshot(source)
        elif name == 'backfill':
            r.expect(r.git('cat-file blob ' + r.missing) == b'three', 'missing promised blob')
        else:
            r.expect(r.git('cat-file -t ' + r.incoming) == b'commit', 'missing incoming commit')
            r.expect(r.oid() == (r.incoming if name == 'pull' else tip), 'unexpected tip')
    elif name in writers.HISTORY_WRITERS:
        r.overlap('branch peer HEAD', 'rename refs/heads/peer', cmd, held=['refs/heads/peer.lock'])
        r.expect(r.oid('peer') == r.b, 'lost peer tip')
        if name == 'filter-branch':
            r.expect(r.oid('topic') == r.b, 'empty commit not pruned')
        elif name == 'replay':
            r.expect(r.oid('result^') == r.b, 'wrong replay base')
        else:
            r.expect(r.oid() == r.published, 'wrong published tip')
    elif name in writers.UPKEEP_WRITERS:
        r.overlap('config peer.key kept', 'create config.lock', cmd, other_input=data)
        r.expect(r.git('config peer.key') == b'kept', 'lost peer config')
        if name in ('fsck', 'fsck-objects'):
            r.expect((r.dot / 'lost-found/other' / r.dangling).read_bytes() == b'lost\n', 'missing recovered blob')
        if name in ('unpack-objects', 'prune-loose'):
            r.expect(r.loose.exists() == (name == 'unpack-objects'), 'unexpected loose object state')
        if name in ('gc-full', 'repack-all', 'prune-duplicate'):
            r.expect(any(r.packs.glob('*.pack')), 'missing pack')
            r.expect(not list((r.dot / 'objects').glob('[0-9a-f][0-9a-f]/*')), 'loose copies remain')
    elif name in writers.REF_WRITERS or name in writers.OBJECT_WRITERS or name in writers.OUTPUT_WRITERS:
        r.overlap('branch peer HEAD', 'rename refs/heads/peer', cmd,
                  held=['refs/heads/peer.lock'], other_input=data)
        r.expect(r.oid('peer') == r.b, 'lost peer tip')
        if name in writers.OUTPUT_WRITERS:
            check_output(r)
        elif name == 'remote':
            r.extra['remote'] = r.git('config --get-regexp ^remote.origin')
        elif name == 'update-server-info':
            r.extra['advertised'] = (r.dot / 'info/refs').read_bytes()
        elif name == 'pack-branches':
            r.extra['packed'] = (r.dot / 'packed-refs').read_bytes()
    elif name in writers.PATH_WRITERS or name in writers.MERGE_WRITERS:
        # Stop the peer before it takes the lock: it must preserve the new
        # index when it finally stages its own path.
        (r.root / 'peer').write_bytes(b'peer\n')
        r.overlap('add peer', 'create index.lock', cmd, other_input=data)
        r.expect(r.git('show :peer') == b'peer', 'lost concurrent add')
        for path in ('one', 'two', 'two.orig', 'three', 'four', 'moved', 'junk'):
            file = r.root / path
            r.extra[path] = file.read_bytes() if file.exists() else None
        writers.check_local(r, name)
        writers.check_publication(r, name)
    elif name in ('clone-local', 'clone-claimed'):
        # A recursive clone may still be private when the peer arrives.
        # Exactly one writer wins, with the same complete checkout either way.
        dest = r.base / 'copy'
        published = []

        def receipt():
            published.append(dest.stat())

        private = name == 'clone-claimed' and r.exe != GIT
        if name == 'clone-claimed' and r.exe == GIT and sys.platform == 'darwin':
            # The parent links the pack before starting git-submodule.
            r.trace = dict(r.trace, OV_PARENT_ONLY='1')
        r.overlap(cmd, 'after-link .pack', cmd, pause_candidate=True,
                  receipt=receipt, success=(not private, private))
        if published:
            r.expect(os.path.samestat(published[0], dest.stat()), 'replaced peer checkout')
        r.extra['copy'] = r.snapshot(dest)
        if name == 'clone-claimed':
            r.extra['child'] = r.snapshot(dest / 'sub')
            r.expect(not list(r.base.glob('.fori-stage-*')), 'left staging directory')
    elif name.startswith('module-'):
        if name == 'module-fetch':
            r.overlap('-C sub branch saved', 'rename refs/heads/saved', cmd)
            r.expect(r.git('-C sub rev-parse origin/main') == r.fetched, 'nested fetch not published')
        else:
            r.overlap('config peer.key kept', 'create config.lock', cmd)
            r.expect(r.git('config peer.key') == b'kept', 'lost config edit')
        sub = r.root / 'sub'
        if name == 'module-rm':
            writers.check_publication(r, name)
            writers.check_child(r)
        elif name in ('module-deinit', 'module-helper'):
            r.expect(not list(sub.iterdir()), 'submodule not detached')
            r.extra['sub'] = r.snapshot(r.dot / 'modules/sub')
        else:
            r.expect((sub / '.git').is_file(), 'missing gitfile')
            r.extra['sub'] = r.snapshot(sub)
        r.extra['active'] = r.run('config --get submodule.sub.active').stdout
    elif name.startswith('linked-'):
        r.overlap('worktree add --detach ../sibling HEAD', 'after-create worktrees/sibling/locked', cmd,
                  held=['worktrees/sibling/locked'])
        r.extra['sibling'] = r.snapshot(r.base / 'sibling')
        if name == 'linked-add':
            r.extra['linked'] = r.snapshot(r.base / 'linked')
        elif name == 'linked-remove':
            r.expect(not (r.base / 'linked').exists() and not (r.dot / 'worktrees/linked').exists(),
                     'incomplete removal')
        else:
            root = r.base / 'moved'
            r.expect(Path((r.dot / 'worktrees/linked/gitdir').read_text().strip()) == root / '.git', 'bad backlink')
            r.extra['moved'] = r.snapshot(root)
    elif name in ('sparse-set', 'split-index'):
        r.overlap(cmd, 'after-create index.lock', 'add one', pause_candidate=True,
                  held=['index.lock'], success=(True, False))
        r.extra['skip'] = r.git('ls-files -t')
        r.extra['shared'] = bool(r.git('rev-parse --shared-index-path'))
        r.extra['outside'] = (r.root / 'outside/file').exists()
    elif name.startswith('config-'):
        r.overlap('config peer.key kept', 'create config.lock', cmd)
        r.extra['values'] = r.git(['config', '--get-regexp', r'^(peer|start|finish|edited)\.'])
        r.expect(b'peer.key kept' in r.extra['values'], 'lost peer edit')
    elif name == 'bisect-start':
        r.overlap(cmd, 'rename refs/bisect/bad', 'branch peer HEAD', pause_candidate=True)
        r.extra['bisect'] = r.oid('BISECT_HEAD')
    elif name == 'am-apply':
        r.overlap(cmd, 'rename refs/heads/main', 'am', pause_candidate=True, stdin=data, other_input=data,
                  held=['refs/heads/main.lock'], success=(True, False))
        r.expect(not (r.dot / 'rebase-apply').exists(), 'am state left behind')
    elif name == 'notes-merge':
        r.overlap(cmd, 'rename refs/notes/commits', 'notes add -f -m concurrent HEAD', pause_candidate=True,
                  held=['refs/notes/commits.lock'], success=(True, False))
        r.extra['notes'] = r.git('notes list')
    elif name == 'refs-migrate':
        r.overlap('config peer.key kept', 'create config.lock', cmd)
        r.extra['format'] = r.git('rev-parse --show-ref-format')
        r.expect(r.git('config peer.key') == b'kept', 'lost peer edit')
    elif name == 'maintenance-pack':
        r.overlap(cmd, 'after-create objects/maintenance.lock', cmd, pause_candidate=True,
                  held=['objects/maintenance.lock'])
        r.expect((r.dot / 'packed-refs').exists(), 'missing packed refs')
    elif name in ('graph-expire', 'expire-midx'):
        graph = name == 'graph-expire'
        path = 'commit-graph-chain' if graph else 'multi-pack-index'
        r.overlap(cmd, 'after-rename ' + path, 'commit-graph verify' if graph else 'multi-pack-index verify',
                  pause_candidate=True)
        r.extra['remaining'] = len(list((r.dot / 'objects').rglob('*.graph' if graph else '*.pack')))
        r.expect(r.extra['remaining'] == 1, 'did not expire obsolete layer')
    elif name == 'store':
        r.overlap(cmd, 'rename test-store', cmd, pause_candidate=True, stdin=data,
                  other_input=data.replace(b'example', b'peer'), success=(True, False))
        r.extra['store'] = (r.base / 'test-store').read_bytes()
        r.expect(not (r.base / 'test-store.lock').exists(), 'store lock not released')
    elif name == 'rerere-record':
        r.overlap(cmd, 'rename MERGE_RR', cmd, pause_candidate=True, held=['MERGE_RR.lock'], success=(True, False))
        r.extra['records'] = (r.dot / 'MERGE_RR').read_bytes()
        r.extra['images'] = sorted(p.read_bytes() for p in r.dot.glob('rr-cache/*/preimage'))
    elif name == 'import-checkpoint':
        r.overlap(cmd, 'rename marks', 'branch checkpoint imported', pause_candidate=True, stdin=data)
        r.extra['marks'] = (r.base / 'marks').read_bytes()
        r.expect(not (r.base / 'marks.lock').exists(), 'marks lock not released')
    else:
        raise AssertionError(name)


for writer in writers.WRITERS:
    case(writer)(effect)


def compare(a, b):
    return [key for key in a.keys() | b.keys() if key not in a or key not in b or a[key] != b[key]]


def pair(args):
    name, base, trace, seeds = args
    fn, table = CASES[name]
    states, outcomes = [], []
    for label, exe in [('control', GIT), ('mixed', FORI)]:
        try:
            r = Repo(base / name / label, exe, trace, table, seeds[table])
            r.name = name
            fn(r)
            states.append(r.verify())
            outcomes.append('/'.join(r.detail))
            if r.errors:
                return False, f'{name} {label} {outcomes}: {r.errors}'
        except Exception as e:
            return False, f'{name} {label}: {e!r}'
    diff = compare(r.refusal, states[1]) if r.refusal is not None else compare(*states)
    return not diff, f'{name} {" ".join(outcomes)}' + (f' differs: {sorted(diff)}' if diff else '')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('cases', nargs='*')
    parser.add_argument('-j', type=int, default=3)
    args = parser.parse_args()
    names = args.cases or list(CASES)
    check(set(names) <= CASES.keys() and len(set(names)) == len(names), 'unknown or duplicate test')
    check(GIT.is_file() and FORI.is_file(), 'set FORI_GIT and FORI to the built binaries')
    start = time.monotonic()
    with tempfile.TemporaryDirectory(prefix='overlap-') as td:
        base = Path(td).resolve()
        trace = build_trace(base)
        for exe in (FORI, GIT):
            require_dynamic(exe, trace, base)
        seeds = {table: Repo(base / str(table), GIT, trace, table) for table in (False, True)}
        r = Repo(base / 'negative', GIT, trace, False, seeds[False])
        check(r.git('--version') == b'git version 2.98.0', 'expected Git 2.98.0')
        r.git('branch receipt')
        before = r.verify()
        r.git('branch -D receipt')
        lost = compare(before, r.verify())
        check(not r.errors and set(lost) == {'refs', 'logs'}, ('negative control', lost, r.errors))
        print('PASS negative: detected missing ref + log with clean fsck', flush=True)
        loader = b'dyld[1]: ' + b'x' * 400 + b' (library not found)'
        check(stderr_excerpt(loader, 180) == loader, 'truncated loader reason')
        failed = 0
        with ThreadPoolExecutor(args.j) as pool:
            for ok, desc in pool.map(pair, [(name, base, trace, seeds) for name in names]):
                print('PASS' if ok else 'FAIL', desc, flush=True)
                failed += not ok
    print(f'{len(names)} pairs, {failed} failures, {time.monotonic()-start:.1f}s')
    return int(bool(failed))


if __name__ == '__main__':
    sys.exit(main())
