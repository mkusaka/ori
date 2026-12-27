/*
 * Counts the changes that a process and its children make to files of
 * repositories, and interferes with one of them. A test tool: it is loaded with
 * DYLD_INSERT_LIBRARIES into upstream's and ori's programs alike.
 *
 * FAULT_ROOT   only paths below this directory count, and of these only the ones
 *              in a directory whose name ends with ".git"
 * FAULT_STATE  a file of 24 bytes, shared by all processes: struct state
 * FAULT_READS  if set, reads of references are steps, too
 * FAULT_HELD   a file that a step that is held creates; it goes on when there is one
 *              with ".go" at the end of the name. Without it, it waits for the next second.
 * FAULT_LOG    gets a line "NUMBER PID OPERATION PATH [PATH]" for each step
 */
#include <errno.h>
#include <dirent.h>
#include <fcntl.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <signal.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/clonefile.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

struct state {
	_Atomic unsigned next;
	unsigned target; /* the number of the step, from 1; 0 for none */
	int action; /* a signal to send instead of the step, or -errno */
	unsigned sticky; /* also fail all later steps */
	unsigned hold; /* the number of a step that waits until the next second has begun, or 0 */
	unsigned also; /* another one */
};

static struct state *state;
static const char *root, *held;
static int reads;
static int log_fd = -1;

/*
 * Whether this is a program of macOS. Where System Integrity Protection is on, these take no inserted library and do not pass the
 * variable on. Where it is off, as on the machines of GitHub Actions, it has to be the same.
 */
static int of_macos(void)
{
	static const char *const places[] = { "/bin/", "/sbin/", "/usr/bin/", "/usr/sbin/", "/usr/libexec/", "/System/" };
	char path[PATH_MAX];
	uint32_t size = sizeof(path);

	if (_NSGetExecutablePath(path, &size))
		return 0;
	for (size_t i = 0; i < sizeof(places) / sizeof(*places); i++)
		if (!strncmp(path, places[i], strlen(places[i])))
			return 1;
	return 0;
}

__attribute__((constructor)) static void load(void)
{
	const char *path = getenv("FAULT_STATE"), *log = getenv("FAULT_LOG");
	int fd;

	if (of_macos()) {
		unsetenv("DYLD_INSERT_LIBRARIES");
		return;
	}
	root = getenv("FAULT_ROOT");
	held = getenv("FAULT_HELD");
	reads = getenv("FAULT_READS") != NULL;
	if (!path || !log || !root || (fd = open(path, O_RDWR)) < 0)
		return;
	state = mmap(NULL, sizeof(*state), PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	close(fd);
	/* Out of the way of programs that count on the lowest numbers. */
	fd = open(log, O_WRONLY | O_APPEND);
	log_fd = fcntl(fd, F_DUPFD_CLOEXEC, 200);
	close(fd);
	if (state == MAP_FAILED || log_fd < 0)
		state = NULL;
}

static int absolute(int dirfd, const char *path, char *out)
{
	size_t len;

	if (*path == '/') {
		*out = 0;
	} else if (dirfd == AT_FDCWD) {
		if (!getcwd(out, PATH_MAX))
			return -1;
	} else if (fcntl(dirfd, F_GETPATH, out) < 0) {
		return -1;
	}
	len = strlen(out);
	snprintf(out + len, 2 * PATH_MAX - len, len ? "/%s" : "%s", path);
	return 0;
}

static int counts(const char *path)
{
	size_t len = strlen(root);

	if (strncmp(path, root, len) || path[len] != '/')
		return 0;
	return strstr(path + len, ".git/") != NULL;
}

/* For the reads: references, packed-refs, tables, and what has the name of a reference beside HEAD, with the directories of these. */
static int listed(const char *path)
{
	size_t len = strlen(root), n;
	const char *name;

	if (!reads || strncmp(path, root, len) || path[len] != '/' || !(name = strstr(path + len, ".git")))
		return 0;
	name += 4;
	if (!*name || !strcmp(name, "/"))
		return 1;
	if (*name++ != '/')
		return 0;
	n = strcspn(name, "/");
	return (n == 4 && !strncmp(name, "refs", n)) || (n == 8 && !strncmp(name, "reftable", n)) || !strcmp(name, "packed-refs") ||
		name[strspn(name, "ABCDEFGHIJKLMNOPQRSTUVWXYZ_")] == 0;
}

/* Until run.py has let another process change something. */
static void hold_for(const char *held)
{
	char go[PATH_MAX];
	int fd = open(held, O_WRONLY | O_CREAT, 0600);

	snprintf(go, sizeof(go), "%s.go", held);
	if (fd >= 0)
		close(fd);
	/* Ends at the latest with the limit of the command. */
	while (access(go, F_OK))
		usleep(2000);
}

/* Into the next second, for what a program does depending on the second. */
static void hold(void)
{
	struct timespec now;

	clock_gettime(CLOCK_REALTIME, &now);
	for (time_t second = now.tv_sec; now.tv_sec == second; clock_gettime(CLOCK_REALTIME, &now)) {
		struct timespec rest = { 0, 1000000000L - now.tv_nsec };

		if (rest.tv_nsec == 1000000000L)
			rest = (struct timespec){ 1, 0 };
		nanosleep(&rest, NULL);
	}
	/* The clock of a file system can be some milliseconds behind. */
	usleep(20000);
}

/* Whether the operation must fail; errno is set. */
static int step(const char *op, const char *path, const char *other)
{
	char line[4 * PATH_MAX];
	unsigned n;
	int len, saved = errno;

	if (!state)
		return 0;
	if (!counts(path) && !(other && counts(other)) && !listed(path)) {
		errno = saved;
		return 0;
	}
	n = atomic_fetch_add(&state->next, 1) + 1;
	len = snprintf(line, sizeof(line), "%u\t%d\t%s\t%s\t%s\n", n, getpid(), op, path, other ? other : "");
	write(log_fd, line, len);
	if (n == state->hold && held)
		hold_for(held);
	else if (n == state->hold || n == state->also)
		hold();
	errno = saved;
	if (!state->target || (state->sticky ? n < state->target : n != state->target))
		return 0;
	if (state->action > 0) {
		raise(state->action);
		return 0;
	}
	errno = -state->action;
	return 1;
}

static int step_at(const char *op, int dirfd, const char *path)
{
	char full[2 * PATH_MAX];
	int saved = errno;

	if (!state || absolute(dirfd, path, full))
		return 0;
	errno = saved;
	return step(op, full, NULL);
}

static int step_two(const char *op, int from_fd, const char *from, int to_fd, const char *to)
{
	char one[2 * PATH_MAX], two[2 * PATH_MAX];

	if (!state || absolute(from_fd, from, one) || absolute(to_fd, to, two))
		return 0;
	return step(op, one, two);
}

static int step_fd(const char *op, int fd)
{
	char path[PATH_MAX];
	int saved = errno;

	if (!state || fcntl(fd, F_GETPATH, path) < 0) {
		errno = saved;
		return 0;
	}
	errno = saved;
	return step(op, path, NULL);
}

/* A read of what is listed. */
static int read_at(const char *op, int dirfd, const char *path)
{
	char full[2 * PATH_MAX];
	int saved = errno;

	if (!reads || !state || absolute(dirfd, path, full) || !listed(full)) {
		errno = saved;
		return 0;
	}
	errno = saved;
	return step(op, full, NULL);
}

static int read_fd(const char *op, int fd)
{
	char path[PATH_MAX];
	int saved = errno;

	if (!reads || !state || fcntl(fd, F_GETPATH, path) < 0 || !listed(path)) {
		errno = saved;
		return 0;
	}
	errno = saved;
	return step(op, path, NULL);
}

#define INTERPOSE(function) \
	__attribute__((used, section("__DATA,__interpose"))) static const struct { \
		const void *ours, *theirs; \
	} interpose_##function = { (const void *)my_##function, (const void *)function };

static int my_openat(int dirfd, const char *path, int flags, ...)
{
	va_list ap;
	int mode;

	va_start(ap, flags);
	mode = flags & O_CREAT ? va_arg(ap, int) : 0;
	va_end(ap);
	if (flags & (O_CREAT | O_TRUNC) && step_at(flags & O_EXCL ? "create" : flags & O_TRUNC ? "truncate" : "append", dirfd, path))
		return -1;
	if (!(flags & (O_CREAT | O_TRUNC)) && (flags & O_ACCMODE) == O_RDONLY && read_at(flags & O_DIRECTORY ? "opendir" : "open", dirfd, path))
		return -1;
	return openat(dirfd, path, flags, mode);
}
INTERPOSE(openat)

static int my_open(const char *path, int flags, ...)
{
	va_list ap;
	int mode;

	va_start(ap, flags);
	mode = flags & O_CREAT ? va_arg(ap, int) : 0;
	va_end(ap);
	return my_openat(AT_FDCWD, path, flags, mode);
}
INTERPOSE(open)

/* The C library opens the files of stdio in a way that cannot be seen. */
static FILE *my_fopen(const char *path, const char *mode)
{
	if (*mode == 'r' && read_at("open", AT_FDCWD, path))
		return NULL;
	return *mode != 'r' && step_at(*mode == 'w' ? "truncate" : "append", AT_FDCWD, path) ? NULL : fopen(path, mode);
}
INTERPOSE(fopen)

#define TWO(function, op, decl, from_fd, from, to_fd, to, call) \
	static int my_##function decl \
	{ \
		return step_two(op, from_fd, from, to_fd, to) ? -1 : function call; \
	} \
	INTERPOSE(function)
#define AT(function, op, decl, fd, path, call) \
	static int my_##function decl \
	{ \
		return step_at(op, fd, path) ? -1 : function call; \
	} \
	INTERPOSE(function)
#define FD(type, function, op, decl, fd, call) \
	static type my_##function decl \
	{ \
		return step_fd(op, fd) ? -1 : function call; \
	} \
	INTERPOSE(function)

TWO(rename, "rename", (const char *a, const char *b), AT_FDCWD, a, AT_FDCWD, b, (a, b))
TWO(renameat, "rename", (int f, const char *a, int g, const char *b), f, a, g, b, (f, a, g, b))
TWO(renamex_np, "rename", (const char *a, const char *b, unsigned c), AT_FDCWD, a, AT_FDCWD, b, (a, b, c))
TWO(link, "link", (const char *a, const char *b), AT_FDCWD, a, AT_FDCWD, b, (a, b))
TWO(linkat, "link", (int f, const char *a, int g, const char *b, int c), f, a, g, b, (f, a, g, b, c))
TWO(clonefile, "clone", (const char *a, const char *b, unsigned c), AT_FDCWD, a, AT_FDCWD, b, (a, b, c))
AT(symlink, "symlink", (const char *a, const char *b), AT_FDCWD, b, (a, b))
AT(unlink, "unlink", (const char *a), AT_FDCWD, a, (a))
AT(unlinkat, "unlink", (int f, const char *a, int c), f, a, (f, a, c))
AT(mkdir, "mkdir", (const char *a, mode_t m), AT_FDCWD, a, (a, m))
AT(mkdirat, "mkdir", (int f, const char *a, mode_t m), f, a, (f, a, m))
AT(rmdir, "rmdir", (const char *a), AT_FDCWD, a, (a))
AT(chmod, "chmod", (const char *a, mode_t m), AT_FDCWD, a, (a, m))
FD(int, fchmod, "chmod", (int fd, mode_t m), fd, (fd, m))
FD(ssize_t, write, "write", (int fd, const void *b, size_t n), fd, (fd, b, n))
/* What stdio calls */
extern ssize_t write_nocancel(int, const void *, size_t) __asm("_write$NOCANCEL");
FD(ssize_t, write_nocancel, "write", (int fd, const void *b, size_t n), fd, (fd, b, n))
FD(ssize_t, pwrite, "write", (int fd, const void *b, size_t n, off_t o), fd, (fd, b, n, o))
FD(ssize_t, writev, "write", (int fd, const struct iovec *v, int n), fd, (fd, v, n))
FD(int, ftruncate, "ftruncate", (int fd, off_t o), fd, (fd, o))
FD(int, fsync, "fsync", (int fd), fd, (fd))

static DIR *my_opendir(const char *path)
{
	return read_at("opendir", AT_FDCWD, path) ? NULL : opendir(path);
}
INTERPOSE(opendir)
static struct dirent *my_readdir(DIR *dir)
{
	return read_fd("readdir", dirfd(dir)) ? NULL : readdir(dir);
}
INTERPOSE(readdir)
#define READ(function, decl, call) \
	static ssize_t my_##function decl \
	{ \
		return read_fd("read", fd) ? -1 : function call; \
	} \
	INTERPOSE(function)
extern ssize_t read_nocancel(int, void *, size_t) __asm("_read$NOCANCEL");
READ(read, (int fd, void *b, size_t n), (fd, b, n))
READ(read_nocancel, (int fd, void *b, size_t n), (fd, b, n))
READ(pread, (int fd, void *b, size_t n, off_t o), (fd, b, n, o))

/* Of what was written to; the descriptor is gone also after an error. */
extern int close_nocancel(int) __asm("_close$NOCANCEL");
#define CLOSE(function) \
	static int my_##function(int fd) \
	{ \
		int saved = errno, flags = fcntl(fd, F_GETFL), fail; \
		errno = saved; \
		fail = flags >= 0 && (flags & O_ACCMODE) != O_RDONLY && step_fd("close", fd); \
		saved = errno; \
		if (function(fd)) \
			return -1; \
		errno = saved; \
		return fail ? -1 : 0; \
	} \
	INTERPOSE(function)
CLOSE(close)
CLOSE(close_nocancel)

static int my_fcntl(int fd, int cmd, ...)
{
	va_list ap;
	void *arg;

	va_start(ap, cmd);
	arg = va_arg(ap, void *);
	va_end(ap);
	if ((cmd == F_FULLFSYNC || cmd == F_BARRIERFSYNC) && step_fd("fsync", fd))
		return -1;
	return fcntl(fd, cmd, arg);
}
INTERPOSE(fcntl)
