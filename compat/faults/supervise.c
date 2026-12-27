/*
 * What interpose.c does on macOS, for Linux: counts the changes that a command
 * and its children make to files of repositories, and interferes with one of
 * them. The kernel itself reports the system calls (seccomp's notification of
 * user space), so that those of static programs, of stdio inside the C library
 * and of syscall() are seen as well; nothing is loaded into the programs.
 *
 * usage: the arguments of the command, with argv[0]. The environment has
 * FAULT_PROGRAM  the file to execute; argv[0] by default
 * FAULT_ROOT, FAULT_STATE, FAULT_LOG  as for interpose.c
 *
 * The process becomes the command; a child that is out of its session watches.
 * What the watcher cannot do gets a line "error" in the log, which run.py
 * refuses, and the process is killed.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/openat2.h>
#include <linux/seccomp.h>
#include <poll.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#if defined(__aarch64__)
#define ARCH AUDIT_ARCH_AARCH64
#elif defined(__x86_64__)
#define ARCH AUDIT_ARCH_X86_64
#else
#error "an architecture that is not supported"
#endif

/* The kernel's: do the system call again, after the handlers of signals. */
#define ERESTARTNOINTR 513

/* Linux 6.6; the same number on all architectures. */
#ifndef SYS_fchmodat2
#define SYS_fchmodat2 452
#endif

struct state {
	unsigned next;
	unsigned target; /* the number of the step, from 1; 0 for none */
	int action; /* a signal to send instead of the step, or -errno */
	unsigned sticky; /* also fail all later steps */
	unsigned hold; /* the number of a step that waits until the next second has begun, or 0 */
	unsigned also; /* another one */
};

/* Which arguments have what is changed. */
enum kind { OPEN, OPENAT, OPENAT2, FD, CLOSE, PATH, AT, TWO, TWO_AT, READ };
static const struct call {
	int nr;
	enum kind kind;
	const char *op;
	int arg; /* the first one that counts */
} calls[] = {
	{ SYS_openat, OPENAT, NULL, 0 },
	{ SYS_openat2, OPENAT2, NULL, 0 },
	{ SYS_renameat2, TWO_AT, "rename", 0 },
	{ SYS_renameat, TWO_AT, "rename", 0 },
	{ SYS_linkat, TWO_AT, "link", 0 },
	{ SYS_symlinkat, AT, "symlink", 1 },
	{ SYS_unlinkat, AT, "unlink", 0 },
	{ SYS_mkdirat, AT, "mkdir", 0 },
	{ SYS_truncate, PATH, "ftruncate", 0 },
	{ SYS_ftruncate, FD, "ftruncate", 0 },
	{ SYS_write, FD, "write", 0 },
	{ SYS_pwrite64, FD, "write", 0 },
	{ SYS_writev, FD, "write", 0 },
	{ SYS_pwritev, FD, "write", 0 },
	{ SYS_pwritev2, FD, "write", 0 },
	{ SYS_sendfile, FD, "write", 0 },
	{ SYS_splice, FD, "write", 2 },
	{ SYS_copy_file_range, FD, "write", 2 },
	{ SYS_fsync, FD, "fsync", 0 },
	{ SYS_fdatasync, FD, "fsync", 0 },
	{ SYS_fchmod, FD, "chmod", 0 },
	{ SYS_fchmodat, AT, "chmod", 0 },
	{ SYS_fchmodat2, AT, "chmod", 0 },
	{ SYS_close, CLOSE, "close", 0 },
	{ SYS_read, READ, "read", 0 },
	{ SYS_pread64, READ, "read", 0 },
	{ SYS_getdents64, READ, "readdir", 0 },
#ifdef SYS_open
	{ SYS_open, OPEN, NULL, 0 },
	{ SYS_creat, PATH, "truncate", 0 },
	{ SYS_rename, TWO, "rename", 0 },
	{ SYS_link, TWO, "link", 0 },
	{ SYS_symlink, PATH, "symlink", 1 },
	{ SYS_unlink, PATH, "unlink", 0 },
	{ SYS_mkdir, PATH, "mkdir", 0 },
	{ SYS_rmdir, PATH, "rmdir", 0 },
	{ SYS_chmod, PATH, "chmod", 0 },
#endif
};
#define CALLS (sizeof(calls) / sizeof(*calls))

static struct state state;
static const char *root, *held;
static int reads;
static int log_fd, listener;

static void die(const char *what)
{
	perror(what);
	exit(125);
}

static int install(void)
{
	struct sock_filter code[8 + 6 * CALLS];
	struct sock_fprog program = { 0, code };
	unsigned n = 0;

#define ADD(...) code[n++] = (struct sock_filter)__VA_ARGS__
#define LOAD(field) ADD(BPF_STMT(BPF_LD | BPF_W | BPF_ABS, field))
	LOAD(offsetof(struct seccomp_data, arch));
	ADD(BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, ARCH, 1, 0));
	ADD(BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS));
	LOAD(offsetof(struct seccomp_data, nr));
	for (unsigned i = 0; i < CALLS; i++) {
		if (calls[i].kind == READ && !reads)
			continue;
		if (!reads && (calls[i].kind == OPEN || calls[i].kind == OPENAT)) {
			int flags = calls[i].kind == OPEN ? 1 : 2;
			ADD(BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, calls[i].nr, 0, 4));
			/* The lower half: both architectures are little endian. */
			LOAD(offsetof(struct seccomp_data, args) + 8 * flags);
			ADD(BPF_JUMP(BPF_JMP | BPF_JSET | BPF_K, O_CREAT | O_TRUNC, 1, 0));
			ADD(BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));
		} else {
			ADD(BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, calls[i].nr, 0, 1));
		}
		ADD(BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_USER_NOTIF));
	}
	ADD(BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW));
	program.len = n;
	if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0))
		die("no_new_privs");
	/* Once the watcher has a call, only a deadly signal interrupts it, so that none is reported twice. */
	return syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER,
		       SECCOMP_FILTER_FLAG_NEW_LISTENER | SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV, &program);
}

/* One descriptor over a socket: sent if FD is one, else received. */
static int pass(int socket, int fd)
{
	char byte = 0, control[CMSG_SPACE(sizeof(int))] = { 0 };
	struct iovec io = { &byte, 1 };
	struct msghdr message = { .msg_iov = &io, .msg_iovlen = 1, .msg_control = control, .msg_controllen = sizeof(control) };
	struct cmsghdr *header = CMSG_FIRSTHDR(&message);

	if (fd >= 0) {
		header->cmsg_level = SOL_SOCKET;
		header->cmsg_type = SCM_RIGHTS;
		header->cmsg_len = CMSG_LEN(sizeof(int));
		memcpy(CMSG_DATA(header), &fd, sizeof(int));
		return sendmsg(socket, &message, 0) == 1 ? 0 : -1;
	}
	if (recvmsg(socket, &message, MSG_CMSG_CLOEXEC) != 1 || !(header = CMSG_FIRSTHDR(&message)) || header->cmsg_type != SCM_RIGHTS)
		return -1;
	memcpy(&fd, CMSG_DATA(header), sizeof(int));
	return fd;
}

/* The rest is what the watcher does. */

static int valid(uint64_t id)
{
	return !ioctl(listener, SECCOMP_IOCTL_NOTIF_ID_VALID, &id);
}

static int memory(pid_t pid, uint64_t address, void *out, size_t size)
{
	char name[64];
	int fd, n;

	snprintf(name, sizeof(name), "/proc/%d/mem", pid);
	fd = open(name, O_RDONLY | O_CLOEXEC);
	if (fd < 0)
		return -2;
	n = pread(fd, out, size, address);
	close(fd);
	return n;
}

/* -1: there is no such string, for which the kernel fails the call; -2: it cannot be read. */
static int string(pid_t pid, uint64_t address, char *out)
{
	size_t len = 0;

	while (len < PATH_MAX) {
		/* Not over the end of a page: the next one may not exist. */
		size_t part = 256 - (address + len) % 256;
		int n;
		if (part > PATH_MAX - len)
			part = PATH_MAX - len;
		n = memory(pid, address + len, out + len, part);
		if (n <= 0)
			return n == -2 ? -2 : -1;
		if (memchr(out + len, 0, n))
			return 0;
		len += n;
	}
	return -1;
}

static int place(pid_t pid, int fd, char *out)
{
	static const char deleted[] = " (deleted)";
	char name[64];
	ssize_t n;

	if (fd == AT_FDCWD)
		snprintf(name, sizeof(name), "/proc/%d/cwd", pid);
	else
		snprintf(name, sizeof(name), "/proc/%d/fd/%d", pid, fd);
	n = readlink(name, out, PATH_MAX - 1);
	if (n < 0)
		return errno == ENOENT ? -1 : -2;
	out[n] = 0;
	if (n > (ssize_t)sizeof(deleted) && !strcmp(out + n - strlen(deleted), deleted))
		out[n - strlen(deleted)] = 0;
	return 0;
}

static int absolute(pid_t pid, int dirfd, uint64_t address, char *out)
{
	char path[PATH_MAX + 1];
	int bad = string(pid, address, path);
	size_t len;

	if (bad)
		return bad;
	*out = 0;
	if (*path != '/' && (bad = place(pid, dirfd, out)))
		return bad;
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

/* Whether what is behind a descriptor can have been written through it. */
static int writable(pid_t pid, int fd)
{
	char name[64], line[256];
	unsigned flags = 0;
	int found = 0;
	FILE *f;

	snprintf(name, sizeof(name), "/proc/%d/fdinfo/%d", pid, fd);
	if (!(f = fopen(name, "re")))
		return errno == ENOENT ? -1 : -2;
	while (!found && fgets(line, sizeof(line), f))
		found = sscanf(line, "flags: %o", &flags) == 1;
	fclose(f);
	return found && (flags & O_ACCMODE) != O_RDONLY;
}

/* A descriptor is gone also after an error of close(). It cannot be closed from here, but it can become another one. */
static int discard(uint64_t id, int fd)
{
	struct seccomp_notif_addfd other = { .id = id, .flags = SECCOMP_ADDFD_FLAG_SETFD, .newfd = fd, .newfd_flags = O_CLOEXEC };
	int null = open("/dev/null", O_RDWR | O_CLOEXEC), bad;

	if (null < 0)
		return -1;
	other.srcfd = null;
	bad = ioctl(listener, SECCOMP_IOCTL_NOTIF_ADDFD, &other) < 0;
	close(null);
	return bad ? -1 : 0;
}

static const char *opened(uint64_t flags)
{
	if (!(flags & (O_CREAT | O_TRUNC)))
		return flags & O_DIRECTORY ? "opendir" : "open";
	return flags & O_EXCL ? "create" : flags & O_TRUNC ? "truncate" : "append";
}

/* 1 if the call is a change, with its operation and paths. */
static int examine(const struct seccomp_notif *request, const char **op, char *one, char *two)
{
	const struct call *call = calls;
	const __u64 *arg = request->data.args;
	pid_t pid = request->pid;
	int bad = 0;

	while (call->nr != request->data.nr)
		call++;
	arg += call->arg;
	*op = call->op;
	*two = 0;
	switch (call->kind) {
	case OPEN:
		*op = opened(arg[1]);
		bad = absolute(pid, AT_FDCWD, arg[0], one);
		break;
	case OPENAT:
		*op = opened(arg[2]);
		bad = absolute(pid, (int)arg[0], arg[1], one);
		break;
	case OPENAT2: {
		struct open_how how;
		int n = memory(pid, arg[2], &how, sizeof(how));
		if (n != sizeof(how))
			return n == -2 ? -2 : -1;
		if (!reads && !(how.flags & (O_CREAT | O_TRUNC)))
			return 0;
		*op = opened(how.flags);
		bad = absolute(pid, (int)arg[0], arg[1], one);
		break;
	}
	case FD:
	case READ:
		bad = place(pid, (int)arg[0], one);
		break;
	case CLOSE:
		if ((bad = place(pid, (int)arg[0], one)) || !counts(one))
			return bad;
		return writable(pid, (int)arg[0]);
	case PATH:
		bad = absolute(pid, AT_FDCWD, arg[0], one);
		break;
	case AT:
		if (call->nr == SYS_unlinkat && arg[2] & AT_REMOVEDIR)
			*op = "rmdir";
		bad = absolute(pid, (int)arg[0], arg[1], one);
		break;
	case TWO:
		if (!(bad = absolute(pid, AT_FDCWD, arg[0], one)))
			bad = absolute(pid, AT_FDCWD, arg[1], two);
		break;
	case TWO_AT:
		if (!(bad = absolute(pid, (int)arg[0], arg[1], one)))
			bad = absolute(pid, (int)arg[2], arg[3], two);
		break;
	}
	if (bad)
		return bad;
	if (!strcmp(*op, "open") || !strcmp(*op, "opendir") || call->kind == READ)
		return listed(one);
	return counts(one) || (*two && counts(two));
}

/* The process of a thread, and whether a signal would do something to the thread now. */
static pid_t process(pid_t tid, int sig, int *effective)
{
	char name[64], line[256];
	unsigned long long blocked = 0, ignored = 0;
	int tgid = 0;
	FILE *f;

	snprintf(name, sizeof(name), "/proc/%d/status", tid);
	if (!(f = fopen(name, "re")))
		return 0;
	while (fgets(line, sizeof(line), f)) {
		sscanf(line, "Tgid: %d", &tgid);
		sscanf(line, "SigBlk: %llx", &blocked);
		sscanf(line, "SigIgn: %llx", &ignored);
	}
	fclose(f);
	*effective = sig > 0 && !((blocked | ignored) >> (sig - 1) & 1);
	return tgid;
}

static void write_line(const char *line, int len)
{
	if (write(log_fd, line, len) != len)
		_exit(1);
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

static void answer(const struct seccomp_notif *request, struct seccomp_notif_resp *response)
{
	static char one[2 * PATH_MAX], two[2 * PATH_MAX], line[4 * PATH_MAX + 100];
	/* The call that a thread does again after the signal: the same step. */
	static struct seccomp_data interrupted;
	static pid_t again;
	int change, effective, saved = 0;
	const char *op;
	pid_t pid;

	response->id = request->id;
	response->flags = SECCOMP_USER_NOTIF_FLAG_CONTINUE;
	if (again == (pid_t)request->pid && !memcmp(&interrupted, &request->data, sizeof(interrupted))) {
		again = 0;
		return;
	}
	change = examine(request, &op, one, two);
	saved = errno;
	if (!valid(request->id))
		return;
	if (change == -2) {
		write_line(line, snprintf(line, sizeof(line), "error\t%d\tcall %d\t%s\n", request->pid, request->data.nr, strerror(saved)));
		kill(request->pid, SIGKILL);
		return;
	}
	if (change <= 0)
		return;
	pid = process(request->pid, state.action, &effective);
	state.next++;
	write_line(line, snprintf(line, sizeof(line), "%u\t%d\t%s\t%s\t%s\n", state.next, pid, op, one, two));
	if (state.next == state.hold && held)
		hold_for(held);
	else if (state.next == state.hold || state.next == state.also)
		hold();
	if (!state.target || (state.sticky ? state.next < state.target : state.next != state.target))
		return;
	if (state.action > 0) {
		syscall(SYS_tgkill, pid, request->pid, state.action);
		if (effective) {
			response->flags = 0;
			response->error = -ERESTARTNOINTR;
			again = request->pid;
			interrupted = request->data;
		}
		return;
	}
	if (request->data.nr == SYS_close && discard(request->id, (int)request->data.args[0])) {
		if (valid(request->id)) {
			write_line(line, snprintf(line, sizeof(line), "error\t%d\tclose\t%s\n", request->pid, strerror(errno)));
			kill(request->pid, SIGKILL);
		}
		return;
	}
	response->flags = 0;
	response->error = state.action;
}

static void watch(void)
{
	struct seccomp_notif_sizes sizes;
	struct seccomp_notif *request;
	struct seccomp_notif_resp *response;
	struct pollfd wait = { .fd = listener, .events = POLLIN };

	if (syscall(SYS_seccomp, SECCOMP_GET_NOTIF_SIZES, 0, &sizes))
		die("sizes of notifications");
	request = calloc(1, sizes.seccomp_notif + sizeof(*request));
	response = calloc(1, sizes.seccomp_notif_resp + sizeof(*response));
	if (!request || !response)
		die("calloc");
	for (;;) {
		if (poll(&wait, 1, -1) < 0 && errno != EINTR)
			die("poll");
		if (!(wait.revents & POLLIN)) {
			/* No process has the filter any more. */
			if (wait.revents & (POLLHUP | POLLERR))
				return;
			continue;
		}
		memset(request, 0, sizes.seccomp_notif);
		memset(response, 0, sizes.seccomp_notif_resp);
		/* ENOENT: the process was killed meanwhile. */
		if (ioctl(listener, SECCOMP_IOCTL_NOTIF_RECV, request)) {
			if (errno != ENOENT && errno != EINTR)
				die("receive");
			continue;
		}
		answer(request, response);
		if (ioctl(listener, SECCOMP_IOCTL_NOTIF_SEND, response) && errno != ENOENT)
			die("send");
	}
}

int main(int argc, char **argv)
{
	const char *program = getenv("FAULT_PROGRAM"), *path = getenv("FAULT_STATE"), *log = getenv("FAULT_LOG");
	int ends[2], fd, status;
	pid_t child;

	root = getenv("FAULT_ROOT");
	held = getenv("FAULT_HELD");
	reads = getenv("FAULT_READS") != NULL;
	if (argc < 1 || !path || !log || !root)
		return 129;
	fd = open(path, O_RDONLY | O_CLOEXEC);
	if (fd < 0 || read(fd, &state, sizeof(state)) != sizeof(state))
		die(path);
	close(fd);
	log_fd = open(log, O_WRONLY | O_APPEND | O_CLOEXEC);
	if (log_fd < 0)
		die(log);
	if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, ends))
		die("socketpair");
	child = fork();
	if (child < 0)
		die("fork");
	if (!child) {
		/* Not a child of the command, and not in its group, which gets signals. */
		setsid();
		if ((child = fork()))
			_exit(child < 0);
		close(ends[1]);
		listener = pass(ends[0], -1);
		if (listener < 0)
			_exit(1);
		close(ends[0]);
		if (chdir("/"))
			_exit(1);
		for (fd = 0; fd < 3; fd++)
			close(fd);
		/* 2 is the log, for perror(). */
		for (fd = 0; fd < 3; fd++)
			if (fcntl(log_fd, F_DUPFD, fd) != fd)
				_exit(1);
		watch();
		_exit(0);
	}
	if (waitpid(child, &status, 0) != child || status)
		die("fork");
	close(ends[0]);
	close(log_fd);
	listener = install();
	if (listener < 0)
		die("seccomp (Linux 5.19 or later is needed)");
	if (pass(ends[1], listener))
		die("sendmsg");
	close(listener);
	close(ends[1]);
	unsetenv("FAULT_PROGRAM");
	execv(program ? program : argv[0], argv);
	die(program ? program : argv[0]);
}
