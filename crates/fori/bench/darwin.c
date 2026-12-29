// Unprivileged Darwin counts. Kernel totals include calls inside libSystem;
// named buckets count calls through the corresponding public entry points.
#include <fcntl.h>
#include <mach/mach.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

#define HOOK(fn) __attribute__((used,section("__DATA,__interpose"))) \
    static const struct { const void *replacement, *original; } hook_##fn = {count_##fn, fn};
#define COUNT(type, fn, args, params, field) \
    static type count_##fn args { field++; return fn params; } HOOK(fn)
#define READ(fn, args, params, field) \
    static ssize_t count_##fn args { \
        field++; \
        ssize_t n = fn params; \
        if (n > 0) bytes += n; \
        return n; \
    } HOOK(fn)

static _Atomic long allocations, bytes, reads, preads, readvs, opens, openats;
static _Atomic long env_queries, configs;
// No logging or allocation from within getenv. Keep only Git variable names,
// never values, in fixed slots for the optional single-process startup report.
static char names[128][64];
static _Atomic int capture;
static char *count_getenv(const char *name) {
    long slot = env_queries++;
    if (capture && slot >= 0 && slot < 128 && !strncmp(name, "GIT_", 4)) {
        size_t n = strspn(name, "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_");
        if (n < sizeof names[0] && !name[n]) memcpy(names[slot], name, n + 1);
    }
    return getenv(name);
}
HOOK(getenv)
__attribute__((constructor)) static void setup(void) {
    capture = getenv("FORI_STARTUP_NAMES") != NULL;
}

static void config_attempt(const char *path) {
    const char *name = strrchr(path, '/');
    name = name ? name + 1 : path;
    if (!strcmp(name, "config") || !strcmp(name, "config.worktree") || !strcmp(name, ".gitconfig")) configs++;
}
static _Atomic long stats, lstats, fstats, fstatats, closes, writes, writevs, accesses;
COUNT(void *, malloc, (size_t n), (n), allocations)
COUNT(void *, calloc, (size_t n, size_t s), (n, s), allocations)
COUNT(void *, realloc, (void *p, size_t n), (p, n), allocations)
COUNT(int, posix_memalign, (void **p, size_t a, size_t n), (p, a, n), allocations)
COUNT(int, stat, (const char *p, struct stat *s), (p, s), stats)
COUNT(int, lstat, (const char *p, struct stat *s), (p, s), lstats)
COUNT(int, fstat, (int f, struct stat *s), (f, s), fstats)
COUNT(int, fstatat, (int f, const char *p, struct stat *s, int flags), (f, p, s, flags), fstatats)
COUNT(int, close, (int f), (f), closes)
COUNT(int, access, (const char *p, int m), (p, m), accesses)
COUNT(ssize_t, write, (int f, const void *p, size_t n), (f, p, n), writes)
COUNT(ssize_t, writev, (int f, const struct iovec *p, int n), (f, p, n), writevs)
READ(read, (int f, void *p, size_t size), (f, p, size), reads)
READ(pread, (int f, void *p, size_t size, off_t off), (f, p, size, off), preads)
READ(readv, (int f, const struct iovec *p, int count), (f, p, count), readvs)

static FILE *count_fopen(const char *p, const char *mode) {
    config_attempt(p);
    return fopen(p, mode);
}
HOOK(fopen)

static int count_open(const char *p, int flags, ...) {
    opens++;
    config_attempt(p);
    if (!(flags & O_CREAT)) return open(p, flags);
    va_list ap;
    va_start(ap, flags);
    int mode = va_arg(ap, int);
    va_end(ap);
    return open(p, flags, mode);
}
HOOK(open)

static int count_openat(int dir, const char *p, int flags, ...) {
    openats++;
    config_attempt(p);
    if (!(flags & O_CREAT)) return openat(dir, p, flags);
    va_list ap;
    va_start(ap, flags);
    int mode = va_arg(ap, int);
    va_end(ap);
    return openat(dir, p, flags, mode);
}
HOOK(openat)

__attribute__((destructor)) static void report(void) {
    task_events_info_data_t info;
    mach_msg_type_number_t n = TASK_EVENTS_INFO_COUNT;
    if (task_info(mach_task_self(), TASK_EVENTS_INFO, (task_info_t)&info, &n) != KERN_SUCCESS) return;
    char buf[1024];
    int len = snprintf(buf, sizeof buf,
        "{\"getenv\":%ld,\"config_opens\":%ld,\"allocations\":%ld,\"bytes_read\":%ld,\"syscalls\":{\"unix\":%d,\"mach\":%d,"
        "\"read\":%ld,\"pread\":%ld,\"readv\":%ld,\"open\":%ld,\"openat\":%ld,"
        "\"stat\":%ld,\"lstat\":%ld,\"fstat\":%ld,\"fstatat\":%ld,\"close\":%ld,"
        "\"write\":%ld,\"writev\":%ld,\"access\":%ld}}\n",
        env_queries, configs, allocations, bytes, info.syscalls_unix, info.syscalls_mach,
        reads, preads, readvs, opens, openats, stats, lstats, fstats, fstatats,
        closes, writes, writevs, accesses);
    int fd = open(getenv("FORI_COUNTERS"), O_WRONLY | O_CREAT | O_APPEND, 0600);
    if (fd >= 0 && len > 0 && len < (int)sizeof buf) write(fd, buf, len);
    if (capture) {
        const char *path = getenv("FORI_STARTUP_NAMES");
        FILE *out = path ? fopen(path, "a") : NULL;
        if (out) {
            for (int i = 0; i < 128; i++) if (names[i][0]) fprintf(out, "%s\n", names[i]);
            fclose(out);
        }
    }
}
