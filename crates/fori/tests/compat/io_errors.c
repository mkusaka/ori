/* Included by overlap.py only for the disposable error trials. */
#include <sys/uio.h>
#include <sys/socket.h>
#include <limits.h>
#include <fnmatch.h>
#ifdef __GLIBC__
#include <stdio_ext.h>
#endif
#ifdef __APPLE__
#include <pthread.h>
#endif

/* A signal notifier can call send while another wrapper holds the getenv lock. */
static volatile sig_atomic_t trace_send;
__attribute__((constructor)) static void configure_send(void) {
    trace_send = getenv("OV_IO_SEND") != NULL;
}

/* One independent O_APPEND description per event. Its offset after write
 * gives a unique ordinal even when several threads or helpers race. */
static int event_size(const char *op, const char *path, off_t bytes) {
    int saved = errno;
    const char *log = getenv("OV_IO_LOG"), *wanted = getenv("OV_IO_OP");
    if (!log) return 0;
    /* Keep the injection ordinal shared between both stdio paths. */
    const char *tag = op;
    if (!strcmp(op,"close:unlinked")) op = "close";
    if (!strcmp(op,"server-info")) {
        tag = bytes < 0 ? "write:format" : "write:buffer";
        op = "write";
    }
    int follow = wanted && strcmp(op,wanted);
    if (follow) {
        const char *next = getenv("OV_IO_FOLLOW"), *again = getenv("OV_IO_AGAIN");
        if (!next || strcmp(op,next) || !again || access(again,F_OK)) { errno = saved; return 0; }
    }
    const char *leaf = getenv(follow ? "OV_IO_FOLLOW_LEAF" : "OV_IO_LEAF");
    if (leaf && fnmatch(leaf,path,FNM_PATHNAME)) { errno = saved; return 0; }
    const char *worker = getenv("OV_IO_WORKER");
    if (worker) {
        static _Atomic unsigned int next;
        static _Thread_local unsigned int slot;
        // Any thread that writes a private object: the main one does where no worker pays.
        if (!strstr(path,"/tmp_objdir-fori-")) return 0;
        if (!slot) slot = atomic_fetch_add(&next,1) + 1;
        if (*worker != '0' && slot != strtoul(worker,NULL,10)) return 0;
        if (getenv("OV_IO_SLOTS")) {
            static _Thread_local char name[16];
            if (snprintf(name,sizeof name,"%u",slot) < 0) _exit(125);
            path = name;
        }
    }
    if (getenv("OV_IO_REDACT")) path = "matched";
    char row[1024] = {0};
    int n = bytes < 0 ? snprintf(row,sizeof row,"%s %s",tag,path) :
                        snprintf(row,sizeof row,"%s:%lld %s",tag,(long long)bytes,path);
    if (n < 0 || n >= sizeof row) _exit(125);
    int fd = REAL(open)(log,O_WRONLY|O_APPEND|O_CLOEXEC);
    if (fd < 0 || REAL(write)(fd,row,sizeof row) != sizeof row) _exit(125);
    off_t end = lseek(fd,0,SEEK_CUR);
    if (REAL(close)(fd) || end <= 0) _exit(125);
    if (follow) {
        // A separate operation after failed compensation, not a third rename.
        if (REAL(mkdir)(getenv("OV_IO_FOLLOW_HIT"),0700)) _exit(125);
        errno = atoi(getenv("OV_IO_FOLLOW_ERR"));
        return 1;
    }
    if (wanted) {
        unsigned long nth = strtoul(getenv("OV_IO_NTH"),NULL,10);
        unsigned long current = end / sizeof row;
        if (current == nth && REAL(mkdir)(getenv("OV_IO_HIT"),0700)) _exit(125);
        if (current == nth || (current > nth && getenv("OV_IO_FULL"))) {
            const char *again = getenv("OV_IO_AGAIN");
            if (again && current == nth + 1 && REAL(mkdir)(again,0700)) _exit(125);
            if (getenv("OV_IO_KILL")) { raise(SIGKILL); _exit(125); }
            if (!strcmp(op,"write") && bytes > 1 && getenv("OV_IO_SHORT")) { errno = saved; return 2; }
            errno = atoi(getenv("OV_IO_ERR"));
            return 1;
        }
    }
    errno = saved;
    return 0;
}

static int event(const char *op, const char *path) {
    return event_size(op,path,-1);
}

/* The three native pack drafts are written together and closed in order.
 * Only a failed close may be followed by unlink-before-close cleanup. */
static int draft_close_trial(const char *op, int fd, const struct stat *st, const char *path, off_t bytes) {
    static _Thread_local struct draft {
        int fd;
        dev_t device;
        ino_t inode;
        off_t size;
        char path[PATH_MAX];
    } drafts[3];
    static _Thread_local unsigned written, closed;
    static _Thread_local int failed;
    if (!strcmp(op,"write")) {
        if (written >= 3 || closed || st->st_nlink != 1 || st->st_size || bytes <= 0) _exit(125);
        struct draft *d = &drafts[written++];
        d->fd = fd;
        d->device = st->st_dev;
        d->inode = st->st_ino;
        d->size = bytes;
        memcpy(d->path,path,strlen(path)+1);
        return 0; /* This trial records only closes. */
    }
    if (written != 3 || closed >= 3) _exit(125);
    struct draft *d = &drafts[closed];
    if (fd != d->fd || st->st_dev != d->device || st->st_ino != d->inode || st->st_size != d->size) _exit(125);
    if (failed) {
        if (strcmp(op,"close") || st->st_nlink != 0) _exit(125);
#ifdef __linux__
        size_t len = strlen(d->path);
        if (strncmp(path,d->path,len) || strcmp(path+len," (deleted)")) _exit(125);
#else
        if (strcmp(path,d->path)) _exit(125);
#endif
        ++closed;
        return event_size("close:unlinked",d->path,d->size);
    }
    if (st->st_nlink != 1 || strcmp(path,d->path)) _exit(125);
    if (!strcmp(op,"fsync")) return 0;
    if (strcmp(op,"close")) _exit(125);
    ++closed;
    failed = event_size(op,path,d->size);
    return failed;
}

/* Darwin can report either hard link after the peer looks up its name.
 * The gate records the exact original, including generated table names. */
static void disputed_close(char *path, const struct stat *fd) {
    const char *peer = getenv("OV_IO_DRAFT_ALIAS");
    if (!peer) return;
    const char *leaf = getenv("OV_IO_LEAF"), *witness = getenv("OV_IO_DRAFT_NAME");
    if (!leaf || !witness) _exit(125);
    int unrelated = strcmp(path,peer) && fnmatch(leaf,path,FNM_PATHNAME);
    if (unrelated && fd->st_nlink != 2) return;
    char original[PATH_MAX];
    ssize_t n = readlink(witness,original,sizeof original);
    if (unrelated && n < 0 && errno == ENOENT) return;
    if (n <= 0 || n >= sizeof original) _exit(125);
    original[n] = 0;
    struct stat a, b;
    /* F_GETPATH can also return the unapproved second link in a negative trial. */
    if (unrelated) {
        if (lstat(original,&a) || (a.st_dev == fd->st_dev && a.st_ino == fd->st_ino)) _exit(125);
        return;
    }
    if (!strcmp(original,peer) || fnmatch(leaf,original,FNM_PATHNAME) ||
        (strcmp(path,peer) && strcmp(path,original)) || fd->st_nlink != 2 ||
        lstat(original,&a) || lstat(peer,&b) || !S_ISREG(a.st_mode) || !S_ISREG(b.st_mode) ||
        a.st_nlink != 2 || b.st_nlink != 2 || a.st_dev != fd->st_dev || b.st_dev != fd->st_dev ||
        a.st_ino != fd->st_ino || b.st_ino != fd->st_ino) _exit(125);
    memcpy(path,original,n+1);
}

static void gate(const char *, const char *);
static int descriptor_size(const char *op, int fd, off_t bytes) {
    int saved = errno;
    struct stat st;
    char path[PATH_MAX];
    if (!getenv("OV_IO_LOG") || fstat(fd,&st)) {
        errno = saved;
        return 0;
    }
    if (fd > 2 && trace_send && !strcmp(op,"write") &&
        (S_ISSOCK(st.st_mode) || S_ISFIFO(st.st_mode))) return event("send","socket");
    if (!strcmp(op,"fsync") ? !(S_ISREG(st.st_mode) || S_ISDIR(st.st_mode)) :
        (!S_ISREG(st.st_mode) || (fcntl(fd,F_GETFL) & O_ACCMODE) == O_RDONLY)) {
        errno = saved;
        return 0;
    }
#ifdef __APPLE__
    if (fcntl(fd,F_GETPATH,path)) _exit(125);
#else
    char name[64];
    snprintf(name,sizeof name,"/proc/self/fd/%d",fd);
    ssize_t n = readlink(name,path,sizeof path);
    if (n < 0 || n == sizeof path) _exit(125);
    path[n] = 0;
#endif
    if (!strcmp(op,"close")) disputed_close(path,&st);
#ifdef DURABILITY
    if (!strcmp(op,"flush") && (!st.st_size || !strstr(path,"/.git/packed-refs.new"))) {
        errno = saved;
        return 0;
    }
#endif
    if (!strcmp(op,"server-info") || !strcmp(op,"marks")) {
        if (!strcmp(op,"marks") ? strcmp(path,getenv("OV_IO_MARKS")) :
            (!strstr(path,"/.git/info/refs_") && !strstr(path,"/.git/objects/info/packs_"))) {
            errno = saved;
            return 0;
        }
        const char *mode = getenv("OV_IO_SERVER_INFO");
        if (!strcmp(op,"server-info") && mode && !strcmp(mode,"rows")) {
            errno = saved;
            return event_size(op,path,bytes);
        }
        op = "write";
    }
#ifdef DURABILITY
    /* Keep the whole publication trace while interrupting a single writer's
     * fsync twice. The third call can fail with a real storage error. */
    const char *terminal = getenv("OV_IO_SYNC_INTR");
    static _Atomic unsigned int calls;
    static _Thread_local int syncing = -1;
    static _Thread_local dev_t device;
    static _Thread_local ino_t inode;
    if (terminal && !strcmp(op,"fsync")) {
        unsigned int i = atomic_fetch_add(&calls,1);
        if (!i) {
            syncing = fd;
            device = st.st_dev;
            inode = st.st_ino;
        }
        if (fd != syncing || st.st_dev != device || st.st_ino != inode) _exit(125);
        int error = i < 2 ? EINTR : i == 2 ? atoi(terminal) : 0;
        if (error) {
            event(error == EINTR ? "fsync-intr" : "fsync-error",path);
            errno = error;
            return 1;
        }
    }
    if (terminal && !strcmp(op,"close") && atomic_load(&calls) == 3 && atoi(terminal)) {
        if (fd != syncing || st.st_dev != device || st.st_ino != inode) _exit(125);
#ifdef __linux__
        /* A literal name ending in the procfs suffix is not an unlinked draft. */
        const char suffix[] = " (deleted)";
        size_t len = strlen(path);
        int deleted = len >= sizeof suffix-1 && !strcmp(path+len-(sizeof suffix-1),suffix);
        if (deleted ? st.st_nlink != 0 : st.st_nlink != 1) _exit(125);
#endif
    }
#endif
    /* One record per call, including the attempted length on a failed write.
     * Never copy the caller's buffer into the trace. */
    if (getenv("OV_IO_GC_DRAFTS") && strstr(path,"/.git/objects/pack/tmp_")) {
        if (!strcmp(op,"close") || !strcmp(op,"fsync")) bytes = st.st_size;
        errno = saved;
        if (!strcmp(getenv("OV_IO_GC_DRAFTS"),"close")) return draft_close_trial(op,fd,&st,path,bytes);
        return event_size(op,path,bytes);
    }
    if (!strcmp(op,"close") && getenv("OV_INDEX_CLOSE")) gate("index-close",path);
    /* A staged commit installs a fresh message even when the bytes match. */
    const char *receipt = getenv("OV_IO_MESSAGE");
    if (receipt && !strcmp(op,"close") && strstr(path,"/.git/COMMIT_EDITMSG.lock")) {
        char identity[64];
        int len = snprintf(identity,sizeof identity,"%llu:%llu",(unsigned long long)st.st_dev,
                           (unsigned long long)st.st_ino);
        int out = REAL(open)(receipt,O_WRONLY|O_CREAT|O_EXCL|O_CLOEXEC,0600);
        if (out < 0 || st.st_nlink != 1 || len <= 0 || len >= sizeof identity ||
            REAL(write)(out,identity,len) != len || REAL(close)(out)) _exit(125);
    }
    /* The driver rewrites the same temporary the parent just prepared. */
    const char *output = getenv("OV_IO_DRIVER_OUTPUT");
    errno = saved;
    return event_size(op,output && !strcmp(output,path) ? "driver-output" : path,
                      getenv("OV_IO_DISK") ? bytes : -1);
}

static int descriptor(const char *op, int fd) {
    return descriptor_size(op,fd,-1);
}

/* Git's uic_printf compares existing output with fwrite and formats stale
 * output directly. The eventual libc flush bypasses write interposition. */
static int server_write(FILE *stream, off_t bytes) {
    return getenv("OV_IO_SERVER_INFO") && descriptor_size("server-info",fileno(stream),bytes);
}

WRAP(vfprintf)(FILE *stream, const char *format, va_list args) {
    if (server_write(stream,-1)) return -1;
    return REAL(vfprintf)(stream,format,args);
} RECORD(vfprintf)

#ifdef __GLIBC__
/* Fortified callers bypass vfprintf. Preserve libc's format checks. */
WRAP(__vfprintf_chk)(FILE *stream, int flag, const char *format, va_list args) {
    if (server_write(stream,-1)) return -1;
    return REAL(__vfprintf_chk)(stream,flag,format,args);
} RECORD(__vfprintf_chk)
#endif

#ifdef __APPLE__
static size_t watch_fwrite
#else
size_t fwrite
#endif
(const void *data, size_t size, size_t count, FILE *stream) {
    if (size && count && server_write(stream,(off_t)(size*count))) return 0;
    return REAL(fwrite)(data,size,count,stream);
} RECORD(fwrite)

/* Buffered output can reach the disk through libc without calling write. */
static int pending_write(FILE *stream) {
    if (!stream || !getenv("OV_IO_DISK")) return 0;
    int fd = fileno(stream);
#ifdef __GLIBC__
    int pending = __fpending(stream) != 0;
#else
    int saved = errno;
    off_t at = lseek(fd,0,SEEK_CUR);
    int pending = at >= 0 && ftello(stream) > at;
    errno = saved;
#endif
    /* The byte count of libc's internal write is unknown. Short writes
     * are injected only where the wrapper can perform the actual prefix. */
    return pending && descriptor("write",fd);
}

/* Persistent ENOSPC also reaches fast-import's buffered marks flush. */
WRAP(fclose)(FILE *stream) {
    if (getenv("OV_IO_MARKS") && descriptor("marks",fileno(stream))) {
        int saved = errno;
        REAL(fclose)(stream);
        errno = saved;
        return EOF;
    }
    int fail = pending_write(stream);
    if (fail) {
        int saved = errno;
#ifdef __GLIBC__
        __fpurge(stream);
#else
        fpurge(stream);
#endif
        REAL(fclose)(stream);
        errno = saved;
        return EOF;
    }
    fail = getenv("OV_IO_DISK") && descriptor("close",fileno(stream));
    int error = errno;
    int fd = -1;
#ifdef DURABILITY
    if (getenv("OV_POWER") && (fcntl(fileno(stream),F_GETFL) & O_ACCMODE) != O_RDONLY)
        fd = dup(fileno(stream));
#endif
    int result = REAL(fclose)(stream);
    if (fd >= 0) {
        if (!result) power_fd("image",fd);
        REAL(close)(fd);
    }
    if (fail) { errno = error; return EOF; }
    return result;
} RECORD(fclose)

#ifdef __APPLE__
#define BYTES(f) static ssize_t watch_##f
#else
#define BYTES(f) ssize_t f
#endif
/* Return a real successful prefix, not a fictitious count after a full write. */
#define SCALAR(f,off,at) BYTES(f)(int fd, const void *data, size_t n off) { \
    int action = descriptor_size("write",fd,(off_t)n); \
    if (action == 1) return -1; \
    if (action == 2) n /= 2; \
    ssize_t r = REAL(f)(fd,data,n at); \
    if (r > 0) power_write(fd,r,pos); return r; } RECORD(f)
#define POSITION(off) , off pos
#define AT_POSITION , pos
#define NOTHING
BYTES(write)(int fd, const void *data, size_t n) {
    int action = descriptor_size("write",fd,(off_t)n);
    if (action == 1) return -1;
    if (action == 2) n /= 2;
    ssize_t r = REAL(write)(fd,data,n);
    if (r > 0) power_write(fd,r,-1);
    return r;
} RECORD(write)
static int vector_action(int fd, const struct iovec **data, int *n, struct iovec *prefix) {
    if (!getenv("OV_IO_DISK")) return descriptor("write",fd);
    size_t bytes = 0;
    for (int i=0; i<*n; ++i) {
        if ((*data)[i].iov_len > (size_t)SSIZE_MAX - bytes) return 0;
        bytes += (*data)[i].iov_len;
    }
    int action = descriptor_size("write",fd,(off_t)bytes);
    if (action == 2) {
        const struct iovec *first = *data;
        while (!first->iov_len) ++first;
        *prefix = *first;
        if (prefix->iov_len == bytes) prefix->iov_len /= 2;
        *data = prefix;
        *n = 1;
    }
    return action == 1;
}
#define VECTOR(f,off,at,position) BYTES(f)(int fd, const struct iovec *data, int n off) { \
    struct iovec prefix; if (vector_action(fd,&data,&n,&prefix)) return -1; \
    ssize_t r = REAL(f)(fd,data,n at); \
    if (r > 0) power_write(fd,r,position); return r; } RECORD(f)
VECTOR(writev,NOTHING,NOTHING,-1)
SCALAR(pwrite,POSITION(off_t),AT_POSITION)
VECTOR(pwritev,POSITION(off_t),AT_POSITION,pos)
#ifndef __APPLE__
SCALAR(pwrite64,POSITION(off64_t),AT_POSITION)
VECTOR(pwritev64,POSITION(off64_t),AT_POSITION,pos)
#endif
#define SYNC(f) WRAP(f)(int fd) { if (descriptor("fsync",fd)) return -1; int r = REAL(f)(fd); \
    if (!r) power_fd("sync",fd); return r; } RECORD(f)
SYNC(fsync)
#ifdef DURABILITY
/* The packed-refs writer flushes stdio before syncing the draft. libc's
 * internal write need not pass through the interposed write function. */
WRAP(fflush)(FILE *stream) {
    if (pending_write(stream)) return EOF;
    int result = REAL(fflush)(stream);
    if (!result && stream) {
        int saved = errno;
        descriptor("flush",fileno(stream));
        power_fd("image",fileno(stream));
        errno = saved;
    }
    return result;
} RECORD(fflush)
#ifdef __APPLE__
/* Only loaded by the single-process durability fixtures. Do not guess the
 * variadic argument type of an unfamiliar operation. */
WRAP(fcntl)(int fd, int cmd, ...) {
    if (cmd == F_FULLFSYNC) {
        if (descriptor(getenv("OV_IO_DISK") ? "fsync" : "fullfsync",fd)) return -1;
        int r = REAL(fcntl)(fd,cmd);
        if (!r) power_fd("sync",fd);
        return r;
    }
    if (cmd == F_GETFD || cmd == F_GETFL || cmd == F_GETOWN) return REAL(fcntl)(fd,cmd);
    va_list args;
    va_start(args,cmd);
    int result;
    switch (cmd) {
    case F_SETFD: case F_SETFL: case F_DUPFD: case F_DUPFD_CLOEXEC: case F_NOCACHE:
        result = REAL(fcntl)(fd,cmd,va_arg(args,int)); break;
    case F_GETPATH:
        result = REAL(fcntl)(fd,cmd,va_arg(args,char *)); break;
    default:
        fprintf(stderr,"unexpected durability fcntl %d\n",cmd); _exit(125);
    }
    va_end(args);
    return result;
}
RECORD(fcntl)
#else
WRAP(sync_file_range)(int fd, off64_t offset, off64_t bytes, unsigned int flags) {
    if (descriptor("writeout",fd)) return -1;
    return REAL(sync_file_range)(fd,offset,bytes,flags);
}
#endif
#endif
#ifndef __APPLE__
SYNC(fdatasync)
#endif
WRAP(close)(int fd) {
    int fail = descriptor("close",fd), error = errno;
    int result = REAL(close)(fd);
    /* A delayed write error still consumes the descriptor. */
    if (fail) { errno = error; return -1; }
    return result;
}
RECORD(close)
#ifdef __APPLE__
WRAP(renamex_np)(const char *a,const char *b,unsigned int flags) {
    if (event("rename",b)) return -1;
    int r = REAL(renamex_np)(a,b,flags);
    if (!r) power("rename",AT_FDCWD,b,AT_FDCWD,a);
    return r;
}
RECORD(renamex_np)
#endif
BYTES(send)(int fd,const void *data,size_t n,int flags) {
    if (trace_send && event("send","socket")) return -1;
    return REAL(send)(fd,data,n,flags);
}
RECORD(send)
BYTES(sendto)(int fd,const void *data,size_t n,int flags,const struct sockaddr *to,socklen_t len) {
    if (trace_send && event("send","socket")) return -1;
    return REAL(sendto)(fd,data,n,flags,to,len);
}
RECORD(sendto)
