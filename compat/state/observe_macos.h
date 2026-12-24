/* The parts of observe.c that depend on macOS. */
#include <libproc.h>
#include <sys/sysctl.h>

#define INTERPOSE(mine, theirs) \
	__attribute__((used, section("__DATA,__interpose"))) \
	static const struct { const void *a, *b; } interpose_##theirs = { (const void *)mine, (const void *)theirs };
#define INTERPOSE_IO INTERPOSE

static uint64_t uptime(void)
{
	return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
}

/* 0 if it is not known. */
static pid_t parent_of(pid_t pid)
{
	struct proc_bsdinfo info;

	return proc_pidinfo(pid, PROC_PIDTBSDINFO, 0, &info, sizeof(info)) == sizeof(info) ? (pid_t)info.pbi_ppid : 0;
}

static int limit_is_realtime(pthread_cond_t *cond)
{
	(void)cond;
	return 1;
}

static int my_sysctl(int *name, u_int n, void *old, size_t *len, void *new, size_t newlen)
{
	int ret = sysctl(name, n, old, len, new, newlen);

	if (!ret && shift && n == 2 && name[0] == CTL_HW && (name[1] == HW_AVAILCPU || name[1] == HW_NCPU) &&
	    old && len && *len == sizeof(int))
		*(int *)old = 1;
	return ret;
}
INTERPOSE(my_sysctl, sysctl)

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

static void observe_stdio(void)
{
	stdio_write = stdout->_write;
	stdout->_write = my_stdio_write;
	stderr->_write = my_stdio_write;
	stdio_read = stdin->_read;
	stdin->_read = my_stdio_read;
}
