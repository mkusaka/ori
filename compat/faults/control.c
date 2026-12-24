/*
 * Publishes a prepared loose object and a reference to it, or a prepared pack
 * in place of another one: correctly, or with a mistake that run.py must find.
 *
 * With RAW it makes the system calls itself; linked statically, nothing of it
 * can be replaced by a library. The mode "handler" is the correct one with a
 * handler for SIGTERM that returns.
 *
 * usage: control MODE OBJECT OBJECT-PATH REFERENCE-FILE OLD-PACK, in the
 * repository; the name of the new pack and its files are in "new-pack".
 */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#ifdef RAW
#include <sys/syscall.h>
#define open(path, flags, ...) ((int)syscall(SYS_openat, AT_FDCWD, path, flags, ##__VA_ARGS__))
#define write(fd, buf, n) syscall(SYS_write, fd, buf, n)
#define rename(from, to) syscall(SYS_renameat2, AT_FDCWD, from, AT_FDCWD, to, 0)
#define unlink(path) syscall(SYS_unlinkat, AT_FDCWD, path, 0)
#define fsync(fd) syscall(SYS_fsync, fd)
#define fchmod(fd, mode) syscall(SYS_fchmod, fd, mode)
#define chmod(path, mode) syscall(SYS_fchmodat, AT_FDCWD, path, mode)
#define close(fd) syscall(SYS_close, fd)
#endif

static int ignore_errors;

static void check(int bad, const char *what)
{
	if (bad && !ignore_errors) {
		perror(what);
		exit(1);
	}
}

static void copy(const char *from, const char *to, int flags)
{
	static char buf[1 << 20];
	int in = open(from, O_RDONLY), out = open(to, O_WRONLY | O_CREAT | flags, 0644);
	ssize_t n;

	check(in < 0 || out < 0, to);
	while ((n = read(in, buf, sizeof(buf))) > 0)
		check(write(out, buf, n) != n, to);
	check(fchmod(out, 0600), to);
	check(fsync(out), to);
	if (close(out)) {
		/* What was open there is gone all the same. */
		struct stat st, now;
		if (!fstat(out, &st) && !stat(to, &now) && st.st_ino == now.st_ino && st.st_dev == now.st_dev)
			exit(3);
		check(1, to);
	}
	close(in);
}

static void publish(const char *from, const char *tmp, const char *to)
{
	copy(from, tmp, O_EXCL);
	check(chmod(tmp, 0644), to);
	check(rename(tmp, to), to);
}

static void handler(int sig)
{
	(void)sig;
}

int main(int argc, char **argv)
{
	const char *mode = argv[1], *oid = argv[2], *object = argv[3], *ref = argv[4], *pack = argv[5];
	char path[4096];

	if (argc != 6)
		return 129;
	(void)oid;
	if (!strcmp(mode, "handler")) {
		/* Without SA_RESTART. */
		struct sigaction action = { .sa_handler = handler };
		sigaction(SIGTERM, &action, NULL);
	}
	if (!strcmp(mode, "pack-first") || !strcmp(mode, "pack-last")) {
		int last = !strcmp(mode, "pack-last");
		for (int i = 0; i < 2; i++) {
			if (i == last) {
				publish("new.pack", ".git/objects/pack/tmp_pack_control", ".git/objects/pack/pack-new.pack");
				publish("new.idx", ".git/objects/pack/tmp_idx_control", ".git/objects/pack/pack-new.idx");
			} else {
				for (int j = 0; j < 3; j++) {
					snprintf(path, sizeof(path), "%s.%s", pack, j == 0 ? "idx" : j == 1 ? "rev" : "pack");
					check(unlink(path) && errno != ENOENT, path);
				}
			}
		}
		return 0;
	}
	ignore_errors = !strcmp(mode, "ignore-errors");
	if (!strcmp(mode, "ref-first")) {
		publish("new.ref", ".git/refs/heads/main.lock", ref);
		publish("new.object", ".git/objects/tmp_obj_control", object);
	} else {
		publish("new.object", ".git/objects/tmp_obj_control", object);
		if (!strcmp(mode, "in-place"))
			copy("new.ref", ref, O_TRUNC);
		else
			publish("new.ref", ".git/refs/heads/main.lock", ref);
	}
	return 0;
}
