/*
 * The parts of observe.c that depend on Linux and glibc.
 *
 * The library is the first one of the program (elf.py), so that its functions
 * take the place of those of the C library with the same names. The C library
 * itself calls write() and read() directly, for stdio, dprintf() and perror():
 * these two are replaced where they are, by a jump at their beginning.
 */
#include <dlfcn.h>
#include <link.h>
#include <sys/mman.h>
#include <sys/syscall.h>

/* What the functions of observe.c call: that of the C library. */
static void *original(void **function, const char *name)
{
	if (!*function)
		*function = dlsym(RTLD_NEXT, name);
	return *function;
}
#define ORIGINAL(function) static void *original_##function;
#define REAL(function) ((__typeof__(function) *)original(&original_##function, #function))
ORIGINAL(pwrite) ORIGINAL(send) ORIGINAL(writev) ORIGINAL(dup) ORIGINAL(dup2) ORIGINAL(fcntl) ORIGINAL(close)
ORIGINAL(fork) ORIGINAL(execve) ORIGINAL(execv) ORIGINAL(execvp) ORIGINAL(posix_spawn) ORIGINAL(posix_spawnp)
ORIGINAL(waitpid) ORIGINAL(clock_gettime) ORIGINAL(gettimeofday) ORIGINAL(time) ORIGINAL(pthread_cond_timedwait)
ORIGINAL(sysconf) ORIGINAL(exit) ORIGINAL(_exit) ORIGINAL(raise) ORIGINAL(kill) ORIGINAL(abort) ORIGINAL(rename)
#define pwrite(...) REAL(pwrite)(__VA_ARGS__)
#define send(...) REAL(send)(__VA_ARGS__)
#define writev(...) REAL(writev)(__VA_ARGS__)
#define dup(...) REAL(dup)(__VA_ARGS__)
#define dup2(...) REAL(dup2)(__VA_ARGS__)
#define fcntl(...) REAL(fcntl)(__VA_ARGS__)
#define close(...) REAL(close)(__VA_ARGS__)
#define fork() REAL(fork)()
#define execve(...) REAL(execve)(__VA_ARGS__)
#define execv(...) REAL(execv)(__VA_ARGS__)
#define execvp(...) REAL(execvp)(__VA_ARGS__)
#define posix_spawn(...) REAL(posix_spawn)(__VA_ARGS__)
#define posix_spawnp(...) REAL(posix_spawnp)(__VA_ARGS__)
#define waitpid(...) REAL(waitpid)(__VA_ARGS__)
#define clock_gettime(...) REAL(clock_gettime)(__VA_ARGS__)
#define gettimeofday(...) REAL(gettimeofday)(__VA_ARGS__)
#define time(...) REAL(time)(__VA_ARGS__)
#define pthread_cond_timedwait(...) REAL(pthread_cond_timedwait)(__VA_ARGS__)
#define sysconf(...) REAL(sysconf)(__VA_ARGS__)
#define exit(...) do { REAL(exit)(__VA_ARGS__); __builtin_unreachable(); } while (0)
#define _exit(...) do { REAL(_exit)(__VA_ARGS__); __builtin_unreachable(); } while (0)
#define raise(...) REAL(raise)(__VA_ARGS__)
#define rename(...) REAL(rename)(__VA_ARGS__)
#define kill(...) REAL(kill)(__VA_ARGS__)
#define abort() do { REAL(abort)(); __builtin_unreachable(); } while (0)
/* These are replaced within the C library. */
#define write(fd, data, len) syscall(SYS_write, fd, data, len)
#define read(fd, data, len) syscall(SYS_read, fd, data, len)

#define EXPORT(mine, name) \
	extern __typeof__(mine) export_##name __asm__(#name) __attribute__((copy(mine), alias(#mine), visibility("default")));
#define INTERPOSE(mine, theirs) EXPORT(mine, theirs)
#define INTERPOSE_IO(mine, theirs) \
	__attribute__((constructor(101))) static void replace_##theirs(void) { replace(#theirs, (void *)mine); }

/* The names for programs with _FILE_OFFSET_BITS=64: the types are the same. */
EXPORT(my_fcntl, fcntl64)
EXPORT(my_pwrite, pwrite64)

static void replace(const char *name, void *mine)
{
#if defined(__aarch64__)
	/* ldr x16, .+8; br x16; the address */
	unsigned char jump[16] = { 0x50, 0, 0, 0x58, 0, 0x02, 0x1f, 0xd6 };
	const size_t address = 8, length = 16;
#elif defined(__x86_64__)
	/* movabs $address, %rax; jmp *%rax */
	unsigned char jump[12] = { 0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xe0 };
	const size_t address = 2, length = 12;
#else
#error "an architecture that is not supported"
#endif
	unsigned char *theirs = dlsym(RTLD_NEXT, name);
	uintptr_t page = (uintptr_t)theirs & -(uintptr_t)getpagesize();
	const ElfW(Sym) *symbol = NULL;
	size_t size = (uintptr_t)theirs + length - page;
	Dl_info info;

	memcpy(jump + address, &mine, sizeof(mine));
	if (!theirs || !dladdr1(theirs, &info, (void **)&symbol, RTLD_DL_SYMENT) || !symbol || symbol->st_size < length ||
	    mprotect((void *)page, size, PROT_READ | PROT_WRITE | PROT_EXEC)) {
		static const char text[] = "observe.c: cannot replace a function of the C library\n";
		write(2, text, sizeof(text) - 1);
		syscall(SYS_exit_group, 125);
	}
	memcpy(theirs, jump, length);
	mprotect((void *)page, size, PROT_READ | PROT_EXEC);
	__builtin___clear_cache((char *)theirs, (char *)theirs + length);
}

static uint64_t uptime(void)
{
	struct timespec t;

	clock_gettime(CLOCK_MONOTONIC, &t);
	return t.tv_sec * 1000000000ull + t.tv_nsec;
}

/* 0 if it is not known. */
static pid_t parent_of(pid_t pid)
{
	char text[512], *end;
	ssize_t n;
	int fd, parent = 0;

	snprintf(text, sizeof(text), "/proc/%d/stat", pid);
	fd = open(text, O_RDONLY | O_CLOEXEC);
	if (fd < 0)
		return 0;
	n = read(fd, text, sizeof(text) - 1);
	close(fd);
	text[n > 0 ? n : 0] = 0;
	/* The name of the program is in parentheses, and can have some itself. */
	if ((end = strrchr(text, ')')))
		sscanf(end + 1, " %*c %d", &parent);
	return parent;
}

/* Whether the clock of a condition variable is CLOCK_REALTIME: see __condvar_get_clockid() in glibc. */
static int limit_is_realtime(pthread_cond_t *cond)
{
	return !(cond->__data.__wrefs & 2);
}

static long my_sysconf(int name)
{
	return shift && name == _SC_NPROCESSORS_ONLN ? 1 : sysconf(name);
}
INTERPOSE(my_sysconf, sysconf)

/* See INTERPOSE_IO. */
static void observe_stdio(void)
{
}
