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
 *   G  the variables GIT_* of the environment, sorted
 *   F  the process was made by a fork: the pid of the parent
 *   X  an exec is attempted: path, argv, the pid of the parent
 *   x  the exec before failed: errno
 *   P  posix_spawn: the pid of the child or an error, path, argv
 *   E  exit status
 *   K  a signal is raised: its number
 *   W  a child has ended: its pid and status
 *   1  bytes written to standard output, 2 to standard error, also with a
 *      duplicate of the descriptor, 0 bytes read from standard input; `a` is
 *      the number of bytes, of which at most CAP per stream are in the log,
 *      and `b` the hash of the stream so far
 *   L  the number of records that were lost before
 *
 * The log is opened for each record, so that the program finds the same file
 * descriptors as without the library.
 */
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <limits.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/sysctl.h>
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
static _Atomic int64_t lost;

static void record(int type, int64_t a, int64_t b, const void *data, size_t len)
{
	struct head h = { 0x5342534f, (uint32_t)len, type, getpid(), a, b, clock_gettime_nsec_np(CLOCK_UPTIME_RAW) };
	struct iovec v[2] = { { &h, sizeof(h) }, { (void *)data, len } };
	int fd, saved = errno;
	int64_t missing;
	struct rlimit limit, more;

	if (!*logfile)
		return;
	fd = open(logfile, O_WRONLY | O_APPEND | O_CLOEXEC);
	if (fd < 0 && errno == EMFILE && !getrlimit(RLIMIT_NOFILE, &limit)) {
		/* The program uses all it may have. */
		more = limit;
		more.rlim_cur += 1;
		setrlimit(RLIMIT_NOFILE, &more);
		fd = open(logfile, O_WRONLY | O_APPEND | O_CLOEXEC);
		setrlimit(RLIMIT_NOFILE, &limit);
	}
	if (fd >= 0) {
		if ((missing = atomic_exchange(&lost, 0))) {
			struct head l = { h.magic, 0, 'L', h.pid, missing, 0, h.time };
			write(fd, &l, sizeof(l));
		}
		if (writev(fd, v, len ? 2 : 1) != (ssize_t)(sizeof(h) + len))
			atomic_fetch_add(&lost, 1);
		close(fd);
	} else {
		atomic_fetch_add(&lost, 1);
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

static _Atomic uint64_t stream_hash[3] = { 0xcbf29ce484222325, 0xcbf29ce484222325, 0xcbf29ce484222325 };
static _Atomic int64_t stream_len[3];
/* For each descriptor above 2 the one of 1 and 2 of which it is a duplicate. */
static _Atomic unsigned char duplicate[1024];

static void stream(int which, const void *data, ssize_t len)
{
	const unsigned char *p = data;
	uint64_t h;
	int64_t before;

	if (len <= 0 || !*logfile)
		return;
	h = stream_hash[which];
	for (ssize_t i = 0; i < len; i++)
		h = (h ^ p[i]) * 0x100000001b3;
	stream_hash[which] = h;
	before = atomic_fetch_add(&stream_len[which], len);
	record('0' + which, len, (int64_t)h, data, before + len <= CAP ? (size_t)len : before < CAP ? (size_t)(CAP - before) : 0);
}

static int stream_of(int fd)
{
	return fd == 1 || fd == 2 ? fd : fd > 2 && fd < 1024 ? duplicate[fd] : 0;
}

static void output(int fd, const void *data, ssize_t len)
{
	int which = stream_of(fd);

	if (which)
		stream(which, data, len);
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

static ssize_t my_pwrite(int fd, const void *data, size_t len, off_t offset)
{
	ssize_t ret = pwrite(fd, data, len, offset);
	output(fd, data, ret);
	return ret;
}
INTERPOSE(my_pwrite, pwrite)

static ssize_t my_send(int fd, const void *data, size_t len, int flags)
{
	ssize_t ret = send(fd, data, len, flags);
	output(fd, data, ret);
	return ret;
}
INTERPOSE(my_send, send)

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

/* These write to the descriptor within the C library. */
static int my_vdprintf(int fd, const char *format, va_list args)
{
	char *text;
	int len = vasprintf(&text, format, args);
	if (len >= 0) {
		if (my_write(fd, text, len) != len)
			len = -1;
		free(text);
	}
	return len;
}
INTERPOSE(my_vdprintf, vdprintf)

static int my_dprintf(int fd, const char *format, ...)
{
	va_list args;
	int ret;
	va_start(args, format);
	ret = my_vdprintf(fd, format, args);
	va_end(args);
	return ret;
}
INTERPOSE(my_dprintf, dprintf)

static void my_perror(const char *s)
{
	const char *error = strerror(errno);
	if (s && *s)
		my_dprintf(2, "%s: %s\n", s, error);
	else
		my_dprintf(2, "%s\n", error);
}
INTERPOSE(my_perror, perror)

static ssize_t my_read(int fd, void *data, size_t len)
{
	ssize_t ret = read(fd, data, len);
	if (!fd)
		stream(0, data, ret);
	return ret;
}
INTERPOSE(my_read, read)

static void duplicated(int from, int to)
{
	if (to > 2 && to < 1024)
		duplicate[to] = stream_of(from);
}

static int my_dup(int fd)
{
	int ret = dup(fd);
	duplicated(fd, ret);
	return ret;
}
INTERPOSE(my_dup, dup)

static int my_dup2(int fd, int to)
{
	int ret = dup2(fd, to);
	if (fd != to)
		duplicated(fd, ret);
	return ret;
}
INTERPOSE(my_dup2, dup2)

static int my_fcntl(int fd, int command, ...)
{
	va_list args;
	void *argument;
	int ret;
	va_start(args, command);
	argument = va_arg(args, void *);
	va_end(args);
	ret = fcntl(fd, command, argument);
	if (command == F_DUPFD || command == F_DUPFD_CLOEXEC)
		duplicated(fd, ret);
	return ret;
}
INTERPOSE(my_fcntl, fcntl)

static int my_close(int fd)
{
	if (fd > 2 && fd < 1024)
		duplicate[fd] = 0;
	return close(fd);
}
INTERPOSE(my_close, close)

/* The C library does not call write() and read() through the table that is replaced. */
static int (*stdio_write)(void *, const char *, int);
static int (*stdio_read)(void *, char *, int);

static int my_stdio_write(void *cookie, const char *data, int len)
{
	int ret = stdio_write(cookie, data, len);
	output(fileno((FILE *)cookie), data, ret);
	return ret;
}

static int my_stdio_read(void *cookie, char *data, int len)
{
	int ret = stdio_read(cookie, data, len);
	if (!fileno((FILE *)cookie))
		stream(0, data, ret);
	return ret;
}

static pid_t my_fork(void)
{
	pid_t ret = fork();
	if (!ret) {
		for (int i = 0; i < 3; i++) {
			stream_hash[i] = 0xcbf29ce484222325;
			stream_len[i] = 0;
		}
		record('F', getppid(), 0, NULL, 0);
	}
	return ret;
}
INTERPOSE(my_fork, fork)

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

/*
 * The clock of a program begins with the second in the file LOG.same, if there is one, and goes on
 * from there: programs of two runs see the same time. See Recorder in run.py.
 */
static int64_t shift;

static void same_clock(void)
{
	char name[PATH_MAX + 8], text[32] = "";
	int saved = errno, fd;

	snprintf(name, sizeof(name), "%s.same", logfile);
	fd = open(name, O_RDONLY | O_CLOEXEC);
	if (fd >= 0) {
		if (read(fd, text, sizeof(text) - 1) > 0)
			shift = strtoll(text, NULL, 10) * 1000000000 - (int64_t)clock_gettime_nsec_np(CLOCK_REALTIME);
		close(fd);
	}
	errno = saved;
}

static void add(struct timespec *t, int64_t ns)
{
	int64_t all = t->tv_sec * 1000000000LL + t->tv_nsec + ns;

	t->tv_sec = all / 1000000000;
	t->tv_nsec = all % 1000000000;
}

static int my_clock_gettime(clockid_t clock, struct timespec *t)
{
	int ret = clock_gettime(clock, t);

	if (!ret && shift && clock == CLOCK_REALTIME)
		add(t, shift);
	return ret;
}
INTERPOSE(my_clock_gettime, clock_gettime)

static int my_gettimeofday(struct timeval *tv, void *zone)
{
	int ret = gettimeofday(tv, zone);
	struct timespec t;

	if (!ret && shift && tv) {
		t.tv_sec = tv->tv_sec;
		t.tv_nsec = tv->tv_usec * 1000;
		add(&t, shift);
		tv->tv_sec = t.tv_sec;
		tv->tv_usec = t.tv_nsec / 1000;
	}
	return ret;
}
INTERPOSE(my_gettimeofday, gettimeofday)

static time_t my_time(time_t *t)
{
	struct timespec now;

	if (!shift)
		return time(t);
	my_clock_gettime(CLOCK_REALTIME, &now);
	if (t)
		*t = now.tv_sec;
	return now.tv_sec;
}
INTERPOSE(my_time, time)

/* Its limit is a time of that clock. */
static int my_pthread_cond_timedwait(pthread_cond_t *cond, pthread_mutex_t *mutex, const struct timespec *limit)
{
	struct timespec t = *limit;

	if (shift)
		add(&t, -shift);
	return pthread_cond_timedwait(cond, mutex, &t);
}
INTERPOSE(my_pthread_cond_timedwait, pthread_cond_timedwait)

/* Then there is one processor, too: which thread finds a delta first decides about the bytes of a pack. */
static int my_sysctl(int *name, u_int n, void *old, size_t *len, void *new, size_t newlen)
{
	int ret = sysctl(name, n, old, len, new, newlen);

	if (!ret && shift && n == 2 && name[0] == CTL_HW && (name[1] == HW_AVAILCPU || name[1] == HW_NCPU) &&
	    old && len && *len == sizeof(int))
		*(int *)old = 1;
	return ret;
}
INTERPOSE(my_sysctl, sysctl)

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

static int compare_strings(const void *a, const void *b)
{
	return strcmp(*(char *const *)a, *(char *const *)b);
}

__attribute__((constructor)) static void start(int argc, char *const *argv, char *const *envp)
{
	const char *name = getenv("ORI_OBSERVE");
	int saved = errno;
	char cwd[PATH_MAX];
	int32_t up[24];
	int n = 0, variables = 0;
	char *variable[256] = { NULL };
	struct proc_bsdinfo info;

	(void)argc;
	if (!name || strlen(name) >= sizeof(logfile))
		return;
	strcpy(logfile, name);
	for (pid_t pid = getppid(); pid > 1 && n < 24; pid = info.pbi_ppid) {
		up[n++] = pid;
		if (proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, sizeof(info)) != sizeof(info))
			break;
	}
	next_second(".tick");
	same_clock();
	record('A', 0, 0, up, n * sizeof(*up));
	if (!getcwd(cwd, sizeof(cwd)))
		strcpy(cwd, "?");
	record_strings('S', 0, 0, cwd, argv);
	for (int i = 0; envp[i]; i++)
		if (!strncmp(envp[i], "GIT_", 4) && variables < 255)
			variable[variables++] = envp[i];
	qsort(variable, variables, sizeof(*variable), compare_strings);
	record_strings('G', 0, 0, "", variable);
	stdio_write = stdout->_write;
	stdout->_write = my_stdio_write;
	stderr->_write = my_stdio_write;
	stdio_read = stdin->_read;
	stdin->_read = my_stdio_read;
	errno = saved;
}
