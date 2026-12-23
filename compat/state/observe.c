/*
 * Records what a process does towards the outside, without changing the tree
 * of processes: programs.py adds this library to copies of the programs under
 * test, upstream's as well as ori's.
 *
 * $ORI_OBSERVE names the log. Each record is written with one call and has the
 * form of `struct head`, followed by `len` bytes:
 *
 *   A  the pids of the ancestors at the start
 *   S  start: the current directory, argv
 *   X  an exec is attempted: path, argv, the pid of the parent
 *   x  the exec before failed: errno
 *   P  posix_spawn: the pid of the child or an error, path, argv
 *   E  exit status
 *   K  a signal is raised: its number
 *   W  a child has ended: its pid and status
 *   1  bytes written to standard output, 2 to standard error; `a` is the
 *      number of bytes, of which at most CAP per stream are in the log, and
 *      `b` the hash of the stream so far
 *
 * The log is opened for each record, so that the program finds the same file
 * descriptors as without the library.
 */
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <limits.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CAP (1 << 20)

struct head {
	uint32_t magic, len;
	int32_t type, pid;
	int64_t a, b;
	uint64_t time;
};

static char logfile[PATH_MAX];

static void record(int type, int64_t a, int64_t b, const void *data, size_t len)
{
	struct head h = { 0x5342534f, (uint32_t)len, type, getpid(), a, b, clock_gettime_nsec_np(CLOCK_UPTIME_RAW) };
	struct iovec v[2] = { { &h, sizeof(h) }, { (void *)data, len } };
	int fd, saved = errno;

	if (!*logfile)
		return;
	fd = open(logfile, O_WRONLY | O_APPEND | O_CLOEXEC);
	if (fd >= 0) {
		writev(fd, v, len ? 2 : 1);
		close(fd);
	}
	errno = saved;
}

/* The strings with their terminating NUL. */
static void record_strings(int type, int64_t a, int64_t b, const char *first, char *const *argv)
{
	size_t len = strlen(first) + 1, n;
	char buf[60000], *p = buf;

	memcpy(p, first, len > 4000 ? (len = 4000) : len);
	p += len;
	for (; *argv; argv++) {
		n = strlen(*argv) + 1;
		if (p + n > buf + sizeof(buf)) {
			memcpy(p - 1, "", 1);
			break;
		}
		memcpy(p, *argv, n);
		p += n;
	}
	record(type, a, b, buf, p - buf);
}

static _Atomic uint64_t stream_hash[3] = { 0, 0xcbf29ce484222325, 0xcbf29ce484222325 };
static _Atomic int64_t stream_len[3];

static void output(int fd, const void *data, ssize_t len)
{
	const unsigned char *p = data;
	uint64_t h;
	int64_t before;

	if ((fd != 1 && fd != 2) || len <= 0 || !*logfile)
		return;
	h = stream_hash[fd];
	for (ssize_t i = 0; i < len; i++)
		h = (h ^ p[i]) * 0x100000001b3;
	stream_hash[fd] = h;
	before = atomic_fetch_add(&stream_len[fd], len);
	record('0' + fd, len, (int64_t)h, data, before + len <= CAP ? (size_t)len : before < CAP ? (size_t)(CAP - before) : 0);
}

#define INTERPOSE(mine, theirs) \
	__attribute__((used, section("__DATA,__interpose"))) \
	static const struct { const void *a, *b; } interpose_##theirs = { (const void *)mine, (const void *)theirs };

static ssize_t my_write(int fd, const void *data, size_t len)
{
	ssize_t ret = write(fd, data, len);
	output(fd, data, ret);
	return ret;
}
INTERPOSE(my_write, write)

static ssize_t my_writev(int fd, const struct iovec *v, int n)
{
	ssize_t ret = writev(fd, v, n), left = ret;
	for (int i = 0; i < n && left > 0; i++) {
		ssize_t part = left < (ssize_t)v[i].iov_len ? left : (ssize_t)v[i].iov_len;
		output(fd, v[i].iov_base, part);
		left -= part;
	}
	return ret;
}
INTERPOSE(my_writev, writev)

/* The C library does not call write() through the table that is replaced. */
static int (*stdio_write)(void *, const char *, int);

static int my_stdio_write(void *cookie, const char *data, int len)
{
	int ret = stdio_write(cookie, data, len);
	output(fileno((FILE *)cookie), data, ret);
	return ret;
}

static int my_execve(const char *path, char *const *argv, char *const *envp)
{
	int ret;
	record_strings('X', getppid(), 0, path, argv);
	ret = execve(path, argv, envp);
	record('x', errno, 0, NULL, 0);
	return ret;
}
INTERPOSE(my_execve, execve)

static int my_execv(const char *path, char *const *argv)
{
	int ret;
	record_strings('X', getppid(), 0, path, argv);
	ret = execv(path, argv);
	record('x', errno, 0, NULL, 0);
	return ret;
}
INTERPOSE(my_execv, execv)

static int my_execvp(const char *path, char *const *argv)
{
	int ret;
	record_strings('X', getppid(), 0, path, argv);
	ret = execvp(path, argv);
	record('x', errno, 0, NULL, 0);
	return ret;
}
INTERPOSE(my_execvp, execvp)

static int my_spawn(pid_t *pid, const char *path, const posix_spawn_file_actions_t *f, const posix_spawnattr_t *a,
		    char *const *argv, char *const *envp)
{
	pid_t child;
	int ret = posix_spawn(&child, path, f, a, argv, envp);
	if (pid)
		*pid = child;
	record_strings('P', ret ? 0 : child, ret, path, argv);
	return ret;
}
INTERPOSE(my_spawn, posix_spawn)

static int my_spawnp(pid_t *pid, const char *path, const posix_spawn_file_actions_t *f, const posix_spawnattr_t *a,
		     char *const *argv, char *const *envp)
{
	pid_t child;
	int ret = posix_spawnp(&child, path, f, a, argv, envp);
	if (pid)
		*pid = child;
	record_strings('P', ret ? 0 : child, ret, path, argv);
	return ret;
}
INTERPOSE(my_spawnp, posix_spawnp)

static pid_t my_waitpid(pid_t pid, int *status, int options)
{
	int st = 0;
	pid_t ret = waitpid(pid, &st, options);
	if (status)
		*status = st;
	if (ret > 0)
		record('W', ret, st, NULL, 0);
	return ret;
}
INTERPOSE(my_waitpid, waitpid)

/* Waits for the next second if the file exists, see Recorder in run.py. */
static void next_second(const char *suffix)
{
	char name[PATH_MAX + 8];
	struct timespec now;
	int saved = errno;

	snprintf(name, sizeof(name), "%s%s", logfile, suffix);
	if (*logfile && !access(name, F_OK)) {
		clock_gettime(CLOCK_REALTIME, &now);
		now.tv_sec = 0;
		now.tv_nsec = 999999999 - now.tv_nsec;
		nanosleep(&now, NULL);
	}
	errno = saved;
}

__attribute__((noreturn)) static void my_exit(int status)
{
	next_second(".tock");
	record('E', status & 0xff, 0, NULL, 0);
	exit(status);
}
INTERPOSE(my_exit, exit)

__attribute__((noreturn)) static void my__exit(int status)
{
	next_second(".tock");
	record('E', status & 0xff, 1, NULL, 0);
	_exit(status);
}
INTERPOSE(my__exit, _exit)

static int my_raise(int sig)
{
	record('K', sig, 0, NULL, 0);
	return raise(sig);
}
INTERPOSE(my_raise, raise)

static int my_kill(pid_t pid, int sig)
{
	if (sig)
		record('K', sig, pid == getpid() ? 0 : pid, NULL, 0);
	return kill(pid, sig);
}
INTERPOSE(my_kill, kill)

__attribute__((noreturn)) static void my_abort(void)
{
	record('K', SIGABRT, 0, NULL, 0);
	abort();
}
INTERPOSE(my_abort, abort)

__attribute__((constructor)) static void start(int argc, char *const *argv, char *const *envp)
{
	const char *name = getenv("ORI_OBSERVE");
	int saved = errno;
	char cwd[PATH_MAX];
	int32_t up[24];
	int n = 0;
	struct proc_bsdinfo info;

	(void)argc;
	(void)envp;
	if (!name || strlen(name) >= sizeof(logfile))
		return;
	strcpy(logfile, name);
	for (pid_t pid = getppid(); pid > 1 && n < 24; pid = info.pbi_ppid) {
		up[n++] = pid;
		if (proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, sizeof(info)) != sizeof(info))
			break;
	}
	next_second(".tick");
	record('A', 0, 0, up, n * sizeof(*up));
	if (!getcwd(cwd, sizeof(cwd)))
		strcpy(cwd, "?");
	record_strings('S', 0, 0, cwd, argv);
	stdio_write = stdout->_write;
	stdout->_write = my_stdio_write;
	stderr->_write = my_stdio_write;
	errno = saved;
}
