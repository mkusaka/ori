// Spawn from a small process: wait4's high water mark can include pre-exec RSS.
#include <errno.h>
#include <fcntl.h>
#include <spawn.h>
#include <string.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

extern char **environ;

static long long ns(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) exit(2);
    return t.tv_sec * 1000000000LL + t.tv_nsec;
}

int main(int argc, char **argv) {
    posix_spawn_file_actions_t actions;
    int server = argc > 2 && !strcmp(argv[1], "--server");
    if (server) argv++;
    if (argc < 2 || posix_spawn_file_actions_init(&actions) ||
        (!server && posix_spawn_file_actions_addopen(&actions, 1, "/dev/null", O_WRONLY, 0))) return 2;
    pid_t pid;
    struct rusage u;
    int status;
    long long start = ns();
    int err = posix_spawn(&pid, argv[1], &actions, NULL, argv + 1, environ);
    if (err) { errno = err; perror(argv[1]); return 2; }
    while (wait4(pid, &status, 0, &u) < 0) if (errno != EINTR) return 2;
    long long elapsed = ns() - start;
    long rss = u.ru_maxrss;
#ifdef __linux__
    rss *= 1024;
#endif
    if (server) {
        const char *path = getenv("FORI_SERVER_LOG");
        if (!path) return 2;
        FILE *log = fopen(path, "a");
        if (!log || fprintf(log, "%lld %ld %lld\n", elapsed, rss, start) < 0 || fclose(log)) return 2;
        return WIFEXITED(status) ? WEXITSTATUS(status) : 1;
    }
    printf("%d %lld %.6f %ld %ld %ld %.6f %ld %ld %ld %lld\n",
           WIFEXITED(status) ? WEXITSTATUS(status) : -WTERMSIG(status),
           elapsed, u.ru_utime.tv_sec + u.ru_stime.tv_sec +
           (u.ru_utime.tv_usec + u.ru_stime.tv_usec) / 1e6, rss, u.ru_minflt, u.ru_majflt,
           u.ru_stime.tv_sec + u.ru_stime.tv_usec / 1e6, u.ru_inblock, u.ru_nvcsw, u.ru_nivcsw, start);
    return 0;
}
