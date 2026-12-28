// Git uses the system libz. Count bytes produced (including delta programs),
// not final blob sizes. Run separately so this probe never affects Ir or RSS.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include <zlib.h>
#ifndef __APPLE__
#include <dlfcn.h>
#endif

static _Atomic unsigned long long produced;
static _Atomic unsigned long calls;

#ifdef __APPLE__
static int observe(z_streamp stream, int flush) {
    int (*next)(z_streamp, int) = inflate;
#else
int inflate(z_streamp stream, int flush) {
    int (*next)(z_streamp, int) = dlsym(RTLD_NEXT, "inflate");
    if (!next) return Z_STREAM_ERROR;
#endif
    uInt before = stream ? stream->avail_out : 0;
    int result = next(stream, flush);
    if (stream && stream->avail_out <= before) {
        produced += before - stream->avail_out;
        calls++;
    }
    return result;
}

#ifdef __APPLE__
__attribute__((used, section("__DATA,__interpose")))
static const struct { const void *replacement, *original; } hook = {observe, inflate};
#endif

__attribute__((destructor)) static void record(void) {
    const char *log = getenv("FORI_INFLATE_LOG");
    if (!log || !calls) return;
    char line[32];
    int n = snprintf(line, sizeof line, "%llu\n", atomic_load(&produced));
    int fd = open(log, O_WRONLY | O_APPEND | O_CREAT, 0600);
    if (fd < 0) return;
    if (n > 0 && (size_t)n < sizeof line && write(fd, line, n) != n) perror("inflate count");
    close(fd);
}
