#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdarg.h>
#include <string.h>
#include <unistd.h>
#include <sys/stat.h>
#include <sys/syscall.h>
/* as Linux's own FAT and exFAT: dots at the end of a name are left off */
static const char*cut(const char*p,char*o){ if(!p||!strstr(p,"/files")||strlen(p)>4000) return p; char*w=o; for(const char*q=p;;q++){ if(*q=='/'||!*q){ while(w>o&&w[-1]=='.'&&!(w-1>=o+0&&(w-1==o||w[-2]=='/'))) w--; } *w++=*q; if(!*q) break;} return o;}
int renameat2(int x,const char*a,int y,const char*b,unsigned f){char m[4100],n[4100];return syscall(SYS_renameat2,x,cut(a,m),y,cut(b,n),f);}
int statx(int d,const char*restrict p,int fl,unsigned m,struct statx*restrict b){char n[4100];return syscall(SYS_statx,d,cut(p,n),fl,m,b);}
int open64(const char*p,int f,...){va_list v;va_start(v,f);int m=va_arg(v,int);va_end(v);char n[4100];return syscall(SYS_openat,AT_FDCWD,cut(p,n),f,m);}
int mkdir(const char*p,mode_t m){char n[4100];return syscall(SYS_mkdirat,AT_FDCWD,cut(p,n),m);}
int unlink(const char*p){char n[4100];return syscall(SYS_unlinkat,AT_FDCWD,cut(p,n),0);}
