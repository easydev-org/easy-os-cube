/* unix_sock_test — raw-syscall (no libc) guest test for linuxserver AF_UNIX. */
typedef long i64; typedef unsigned short u16;
static i64 sc(i64 n, i64 a, i64 b, i64 c, i64 d, i64 e, i64 f){ i64 r; register i64 r10 __asm__("r10")=d; register i64 r8 __asm__("r8")=e; register i64 r9 __asm__("r9")=f; __asm__ volatile("syscall":"=a"(r):"a"(n),"D"(a),"S"(b),"d"(c),"r"(r10),"r"(r8),"r"(r9):"rcx","r11","memory"); return r; }
static i64 sys3(i64 n,i64 a,i64 b,i64 c){return sc(n,a,b,c,0,0,0);}
static int slen(const char*s){int n=0;while(s[n])n++;return n;}
static void puts_(const char*s){ sys3(1,1,(i64)s,slen(s)); }
static void putn(i64 v){ char b[24]; int n=0; if(v<0){b[n++]='-';v=-v;} char t[24]; int m=0; if(v==0)t[m++]='0'; while(v>0){t[m++]='0'+v%10;v/=10;} while(m>0)b[n++]=t[--m]; b[n++]='\n'; sys3(1,1,(i64)b,n); }
struct sockaddr_un { u16 family; char path[108]; };
static void msleep(int ms){ struct { i64 s, ns; } ts = { ms/1000, (ms%1000)*1000000L }; sys3(35, (i64)&ts, 0, 0); }
__asm__(
".global _start\n"
"_start:\n"
"  xor %rbp, %rbp\n"
"  and $-16, %rsp\n"
"  call main\n"
"  hlt\n"
);
void main(void){
  int fails = 0;
  puts_("UNIX_TEST_START\n");
  /* socketpair(AF_UNIX, SOCK_STREAM, 0, sv) */
  { int sv[2] = {-1,-1}; i64 r = sc(53,1,1,0,(i64)sv,0,0);
    puts_("socketpair="); putn(r);
    if (r == 0) {
      char m[4]={'P','A','I','R'}; i64 w=sys3(1,sv[0],(i64)m,4); char b[8]={0}; i64 n=sys3(0,sv[1],(i64)b,4);
      puts_(" pair_w="); putn(w); puts_(" pair_n="); putn(n);
      if (n==4 && b[0]=='P' && b[3]=='R') puts_("PAIR_OK\n"); else fails++;
      /* shutdown(SHUT_WR) on sv[1] -> sv[0] sees EOF */
      sys3(48,sv[1],1,0); char e[4]; i64 en=sys3(0,sv[0],(i64)e,4);
      puts_(" eof_n="); putn(en); if (en==0) puts_("EOF_OK\n"); else fails++;
      sys3(3,sv[0],0,0); sys3(3,sv[1],0,0);
    } else fails++;
  }
  /* pathname listener/connect via fork */
  const char *path="/tmp/xsock";
  sys3(87, (i64)path, 0, 0);
  i64 pid = sys3(57,0,0,0);
  if (pid == 0) {
    msleep(150);
    i64 s = sys3(41,1,1,0);
    struct sockaddr_un a; for(unsigned i=0;i<sizeof a;i++)((char*)&a)[i]=0; a.family=1; for(int i=0;path[i];i++)a.path[i]=path[i];
    i64 c = sys3(42,s,(i64)&a,sizeof a);
    if (c==0) { sys3(1,s,(i64)"ping-from-child",15); char b[32]={0}; i64 n=sys3(0,s,(i64)b,32); puts_("CHILD n="); putn(n); puts_("CHILD got="); puts_(b); puts_("\n"); }
    else { puts_("CHILD connect="); putn(c); }
    sys3(3,s,0,0); sys3(60,0,0,0); for(;;){}
  }
  i64 s = sys3(41,1,1,0);
  struct sockaddr_un a; for(unsigned i=0;i<sizeof a;i++)((char*)&a)[i]=0; a.family=1; for(int i=0;path[i];i++)a.path[i]=path[i];
  i64 b = sys3(49,s,(i64)&a,sizeof a);
  i64 l = sys3(50,s,8,0);
  i64 c = -1; for (int i=0;i<100 && c<0;i++) { c = sys3(43,s,0,0); if (c<0) msleep(50); }
  puts_("PARENT bind="); putn(b); puts_("PARENT listen="); putn(l); puts_("PARENT accept="); putn(c);
  if (c >= 0) {
    char buf[64]={0}; i64 n=-1; for (int i=0;i<100 && n<=0;i++) { n=sys3(0,c,(i64)buf,64); if(n<=0) msleep(50); }
    puts_("PARENT read="); putn(n); puts_("PARENT got="); puts_(buf); puts_("\n");
    sys3(1,c,(i64)"pong",4);
    sys3(3,c,0,0);
    if (n==15 && buf[0]=='p' && buf[13]=='l') puts_("ROUNDTRIP_OK\n"); else fails++;
  } else fails++;
  sys3(3,s,0,0); sys3(87,(i64)path,0,0);
  int st=0; sys3(61, pid, (i64)&st, 0);
  if (fails==0) { puts_("UNIX_SOCK_OK\n"); sys3(60,0,0,0); }
  puts_("UNIX_SOCK_FAIL\n"); sys3(60,1,0,0); for(;;){}
}
