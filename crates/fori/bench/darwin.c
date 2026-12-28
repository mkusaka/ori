// Unprivileged Darwin counts. Kernel totals include calls inside libSystem;
// the named buckets count calls through the corresponding public entry points.
#include <fcntl.h>
#include <mach/mach.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

#define HOOK(fn) __attribute__((used,section("__DATA,__interpose"))) \
static const struct { const void *replacement, *original; } hook_##fn = {count_##fn, fn};
#define COUNT(type,fn,args,params,field) \
static type count_##fn args { field++; return fn params; } HOOK(fn)
static _Atomic long allocations, bytes, reads, preads, opens, stats, lstats, fstats, closes, writes, accesses;
COUNT(void *, malloc, (size_t n), (n), allocations)
COUNT(void *, calloc, (size_t n,size_t s), (n,s), allocations)
COUNT(void *, realloc, (void *p,size_t n), (p,n), allocations)
COUNT(int, stat, (const char *p,struct stat *s), (p,s), stats)
COUNT(int, lstat, (const char *p,struct stat *s), (p,s), lstats)
COUNT(int, fstat, (int f,struct stat *s), (f,s), fstats)
COUNT(int, close, (int f), (f), closes)
COUNT(int, access, (const char *p,int m), (p,m), accesses)
COUNT(ssize_t, write, (int f,const void *p,size_t n), (f,p,n), writes)
static int count_open(const char *p,int flags,...) {
    opens++;
    if (!(flags & O_CREAT)) return open(p,flags);
    va_list ap;
    va_start(ap,flags);
    int mode=va_arg(ap,int);
    va_end(ap);
    return open(p,flags,mode);
}
HOOK(open)
static ssize_t count_read(int fd,void *buf,size_t size) {
    reads++;
    ssize_t n=read(fd,buf,size);
    if (n>0) bytes+=n;
    return n;
}
HOOK(read)
static ssize_t count_pread(int fd,void *buf,size_t size,off_t off) {
    preads++;
    ssize_t n=pread(fd,buf,size,off);
    if (n>0) bytes+=n;
    return n;
}
HOOK(pread)
__attribute__((destructor)) static void report(void) {
    task_events_info_data_t info;
    mach_msg_type_number_t n=TASK_EVENTS_INFO_COUNT;
    if(task_info(mach_task_self(), TASK_EVENTS_INFO,(task_info_t)&info,&n)!=KERN_SUCCESS) return;
    char buf[1024];
    int len=snprintf(buf,sizeof buf,"{\"allocations\":%ld,\"bytes_read\":%ld,\"syscalls\":{\"unix\":%d,\"mach\":%d,\"read\":%ld,\"pread\":%ld,\"open\":%ld,\"stat\":%ld,\"lstat\":%ld,\"fstat\":%ld,\"close\":%ld,\"write\":%ld,\"access\":%ld}}\n",allocations,bytes,info.syscalls_unix,info.syscalls_mach,reads,preads,opens,stats,lstats,fstats,closes,writes,accesses);
    int fd=open(getenv("FORI_COUNTERS"),O_WRONLY|O_CREAT|O_APPEND,0600);
    if(fd>=0 && len>0 && len<(int)sizeof buf) write(fd,buf,len);
}
