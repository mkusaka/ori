/* Optional completed-operation trace, only for tiny disposable fixtures.
 * A write records its resulting file image, not its requested buffer. */
static const char *at_path(int, const char *, char *);

static void power(const char *op, int dir, const char *name, int from_dir, const char *from) {
    int saved = errno;
    const char *log = getenv("OV_POWER"), *root = getenv("OV_POWER_ROOT");
    if (!log) return;
    char a[4096], b[4096], cwd[4096];
    const char *path = at_path(dir,name,a);
    if (!getcwd(cwd,sizeof cwd)) _exit(125);
    int relative = *path != '/';
    size_t n = strlen(root);
    const char *base = relative ? cwd : path;
    if (strncmp(base,root,n) || (base[n] && base[n] != '/')) { errno = saved; return; }
    const char *source = from ? at_path(from_dir,from,b) : "";
    if (strpbrk(path,"\t\n") || strpbrk(source,"\t\n")) _exit(125);
    struct stat st = {0};
    if (strcmp(op,"unlink") && lstat(path,&st)) _exit(125);
    unsigned char bytes[65536];
    size_t size = 0;
    if (((!strcmp(op,"image") || !strncmp(op,"write:",6)) && S_ISREG(st.st_mode)) || S_ISLNK(st.st_mode)) {
        if (st.st_size < 0 || st.st_size >= sizeof bytes) _exit(125);
        size = st.st_size;
        if (S_ISLNK(st.st_mode)) {
            if (readlink(path,(char *)bytes,sizeof bytes) != size) _exit(125);
        } else {
            int fd = REAL(open)(path,O_RDONLY|O_CLOEXEC);
            if (fd < 0 || read(fd,bytes,size) != size || REAL(close)(fd)) _exit(125);
        }
    }
    char row[2*sizeof bytes+16384];
    int at = snprintf(row,sizeof row,"%s\t%s\t%s\t%s\t%llu\t%llu\t%o\t",op,cwd,path,source,
                      (unsigned long long)st.st_dev,(unsigned long long)st.st_ino,st.st_mode);
    if (at < 0 || at >= 16384) _exit(125);
    static const char hex[] = "0123456789abcdef";
    for (size_t i=0; i<size; ++i) {
        row[at++] = hex[bytes[i] >> 4];
        row[at++] = hex[bytes[i] & 15];
    }
    row[at++] = '\n';
    int fd = REAL(open)(log,O_WRONLY|O_APPEND|O_CLOEXEC);
    if (fd < 0 || REAL(write)(fd,row,at) != at || REAL(close)(fd)) _exit(125);
    errno = saved;
}

static void power_fd(const char *op, int fd) {
    int saved = errno;
    if (getenv("OV_POWER")) {
        struct stat st;
        if (!fstat(fd,&st) && st.st_nlink && (S_ISREG(st.st_mode) || S_ISDIR(st.st_mode))) {
            char path[4096];
#ifdef __APPLE__
            if (!fcntl(fd,F_GETPATH,path)) power(op,AT_FDCWD,path,0,NULL);
#else
            char proc[64];
            snprintf(proc,sizeof proc,"/proc/self/fd/%d",fd);
            ssize_t n = readlink(proc,path,sizeof path-1);
            if (n > 0) { path[n] = 0; power(op,AT_FDCWD,path,0,NULL); }
#endif
        }
    }
    errno = saved;
}

static void power_write(int fd, ssize_t count, off_t at) {
    int saved = errno;
    if (getenv("OV_POWER")) {
        if (at < 0) at = lseek(fd,0,SEEK_CUR) - count;
        char op[64];
        if (at < 0) {
            /* Pipes and sockets have no replayable file data. */
            errno = saved;
            return;
        }
        snprintf(op,sizeof op,"write:%lld:%lld",(long long)at,(long long)count);
        power_fd(op,fd);
    }
    errno = saved;
}

WRAP(mkdir)(const char *path, mode_t mode) {
    int r = REAL(mkdir)(path,mode);
    if (!r) power("image",AT_FDCWD,path,0,NULL);
    return r;
} RECORD(mkdir)
WRAP(mkdirat)(int dir,const char *path, mode_t mode) {
    int r = REAL(mkdirat)(dir,path,mode);
    if (!r) power("image",dir,path,0,NULL);
    return r;
} RECORD(mkdirat)
WRAP(symlink)(const char *target,const char *path) {
    int r = REAL(symlink)(target,path);
    if (!r) power("image",AT_FDCWD,path,0,NULL);
    return r;
} RECORD(symlink)
WRAP(symlinkat)(const char *target,int dir,const char *path) {
    int r = REAL(symlinkat)(target,dir,path);
    if (!r) power("image",dir,path,0,NULL);
    return r;
} RECORD(symlinkat)
