// Launch all linked-worktree probes before waiting. Keep this launcher small:
// it is included in both arms and must pass through Darwin counter variables.
#include <errno.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc != 3 || chdir(argv[1])) return 2;
    int started = 0, failed = 0;
    for (; started < 20; ++started) {
        pid_t child = fork();
        if (child < 0) {
            failed = 1;
            break;
        }
        if (!child) {
            char dir[8];
            snprintf(dir, sizeof dir, "%d", started);
            if (chdir(dir)) _exit(2);
            execl(argv[2], argv[2], "status", "--porcelain=v2", "-z", (char *)NULL);
            _exit(127);
        }
    }
    while (started) {
        int status;
        if (wait(&status) < 0) {
            if (errno == EINTR) continue;
            return 2;
        }
        if (!WIFEXITED(status) || WEXITSTATUS(status)) failed = 1;
        --started;
    }
    return failed;
}
