#define _GNU_SOURCE
#include <dirent.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/stat.h>
#include <sys/syscall.h>
/* as Linux's exFAT and NTFS: names that differ only in capital letters, one letter at a time, are one name (ASCII and Greek) */
static int next(const char**p){ const unsigned char*s=(const unsigned char*)*p; int c=*s;
 if(c>=0xC0&&c<0xE0&&s[1]){ c=(c&31)<<6|(s[1]&63); *p+=2; } else *p+=1;
 if(c>='a'&&c<='z') return c-32; if(c==0x3C2) return 0x3A3; if(c>=0x3B1&&c<=0x3C9) return c-32; return c; }
static int same(const char*a,const char*b){ while(*a&&*b) if(next(&a)!=next(&b)) return 0; return !*a&&!*b; }
static const char*fit(const char*p,char*o){
 const char*q=p?strstr(p,"/files/"):0; if(!q||strlen(p)>4000) return p;
 size_t n=q+6-p; memcpy(o,p,n); o[n]=0; q+=6;
 while(*q=='/'){ while(*q=='/') q++; const char*e=strchrnul(q,'/'); if(e==q) break;
  char name[300]; if(e-q>299) return p; memcpy(name,q,e-q); name[e-q]=0; q=e;
  DIR*d=opendir(o); if(d){ struct dirent*x; while((x=readdir(d))) if(same(x->d_name,name)){ strcpy(name,x->d_name); break; } closedir(d); }
  strcat(o,"/"); strcat(o,name); }
 return o; }
int renameat2(int x,const char*a,int y,const char*b,unsigned f){char m[4400],n[4400];return syscall(SYS_renameat2,x,fit(a,m),y,fit(b,n),f);}
int rename(const char*a,const char*b){return renameat2(AT_FDCWD,a,AT_FDCWD,b,0);}
int statx(int d,const char*restrict p,int fl,unsigned m,struct statx*restrict b){char n[4400];return syscall(SYS_statx,d,fit(p,n),fl,m,b);}
int open64(const char*p,int f,...){va_list v;va_start(v,f);int m=va_arg(v,int);va_end(v);char n[4400];return syscall(SYS_openat,AT_FDCWD,fit(p,n),f,m);}
int mkdir(const char*p,mode_t m){char n[4400];return syscall(SYS_mkdirat,AT_FDCWD,fit(p,n),m);}
int unlink(const char*p){char n[4400];return syscall(SYS_unlinkat,AT_FDCWD,fit(p,n),0);}
