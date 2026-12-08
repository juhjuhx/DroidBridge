/* DropBridge single-file launcher. No CRT; embedded daemon verified before execution.
   Creates a private per-user executable cache and opens authenticated UI only after readiness. */
typedef __WCHAR_TYPE__ W;
typedef unsigned long D; typedef int B; typedef void* H; typedef const W* CW; typedef unsigned short WORD; typedef unsigned char BYTE;
#define API __declspec(dllimport)
#define INVALID ((H)(long long)-1)
#define WAIT_TIMEOUT 258
#define N 4096
extern API D GetEnvironmentVariableW(CW,W*,D);
extern API B CreateDirectoryW(CW,void*);
extern API H CreateMutexW(void*,B,CW);
extern API D GetLastError(void);
extern API H CreateFileW(CW,D,D,void*,D,D,H);
extern API B ReadFile(H,void*,D,D*,void*);
extern API B WriteFile(H,const void*,D,D*,void*);
extern API B FlushFileBuffers(H);
extern API B CloseHandle(H);
extern API B DeleteFileW(CW);
extern API B MoveFileExW(CW,CW,D);
extern API D WaitForSingleObject(H,D);
extern API void Sleep(D);
extern API void ExitProcess(D);
extern API B TerminateProcess(H,unsigned int);
extern API H ShellExecuteW(H,CW,CW,CW,CW,int);
extern API int MessageBoxW(H,CW,CW,unsigned int);
extern API H WinHttpOpen(CW,D,CW,CW,D);
extern API B WinHttpSetTimeouts(H,int,int,int,int);
extern API H WinHttpConnect(H,CW,WORD,D);
extern API H WinHttpOpenRequest(H,CW,CW,CW,CW,const W**,D);
extern API B WinHttpSendRequest(H,CW,D,void*,D,D,unsigned long long);
extern API B WinHttpReceiveResponse(H,void*);
extern API B WinHttpQueryHeaders(H,D,CW,void*,D*,D*);
extern API B WinHttpCloseHandle(H);
typedef struct {D cb; W *reserved,*desktop,*title; D x,y,xsize,ysize,xcount,ycount,fill,flags; WORD show,cb2; BYTE* reserved2; H in,out,err;} SI;
typedef struct {H process,thread;D pid,tid;} PI;
extern API B CreateProcessW(CW,W*,void*,void*,B,D,void*,CW,SI*,PI*);
extern const unsigned char payload_start[],payload_end[];
static W data[N],exe[N],tmp[N],urlfile[N],cmd[N],url[128],header[128];
static char raw[128]; static SI si; static PI pi;
static D len(CW s){D n=0;while(s[n])n++;return n;}
static B copy(W *d,CW s){D n=len(s);if(n>=N)return 0;for(D i=0;i<=n;i++)d[i]=s[i];return 1;}
static B cat(W *d,CW s){D n=len(d),m=len(s);if(n+m>=N)return 0;for(D i=0;i<=m;i++)d[n+i]=s[i];return 1;}
static void die(CW s){MessageBoxW(0,s,L"DropBridge",0x10);ExitProcess(1);}
static B ready(void){
 H f=CreateFileW(urlfile,0x80000000,7,0,3,0x80,0); if(f==INVALID)return 0;
 D n=0;B ok=ReadFile(f,raw,sizeof(raw)-1,&n,0);CloseHandle(f);if(!ok||n>=sizeof(raw))return 0;
 static const char prefix[]="http://127.0.0.1:"; D k=sizeof(prefix)-1;
 if(n<=k)return 0;
 for(D i=0;i<k;i++)if(raw[i]!=prefix[i])return 0;
 D port=0, digits=0;
 while(k<n && raw[k]>='0' && raw[k]<='9'){if(++digits>5)return 0;port=port*10+(raw[k++]-'0');}
 static const char suffix[]="/#token=";
 if(!port||port>65535||n!=k+sizeof(suffix)-1+32)return 0;
 for(D i=0;i<sizeof(suffix)-1;i++)if(raw[k++]!=suffix[i])return 0;
 for(D i=k;i<n;i++){char c=raw[i];if(!((c>='0'&&c<='9')||(c>='a'&&c<='f')||(c>='A'&&c<='F')))return 0;}
 for(D i=0;i<n;i++)url[i]=(W)raw[i];url[n]=0;
 static const W h[]=L"X-DropBridge-Token: ";D hlen=sizeof(h)/sizeof(W)-1;
 for(D i=0;i<hlen;i++)header[i]=h[i];for(D i=0;i<32;i++)header[hlen+i]=(W)raw[k+i];header[hlen+32]=13;header[hlen+33]=10;header[hlen+34]=0;
 H sess=WinHttpOpen(L"DropBridge/0.1",1,0,0,0);if(!sess)return 0;
 WinHttpSetTimeouts(sess,500,500,500,500);
 H conn=WinHttpConnect(sess,L"127.0.0.1",(WORD)port,0);H req=0;D status=0,sz=sizeof(status);
 if(conn){req=WinHttpOpenRequest(conn,L"GET",L"/api/ready",0,0,0,0);
  if(req&&WinHttpSendRequest(req,header,(D)-1,0,0,0,0)&&WinHttpReceiveResponse(req,0))WinHttpQueryHeaders(req,19|0x20000000,0,&status,&sz,0);
 }
 if(req)WinHttpCloseHandle(req);if(conn)WinHttpCloseHandle(conn);WinHttpCloseHandle(sess);return status==200;
}
/* Compare the complete cached image, including EOF, before execution. */
static B matches_payload(H file, D size) {
 static BYTE buffer[16384];
 D offset=0, count=0;
 while(offset<size) {
  D want=size-offset;
  if(want>sizeof(buffer))want=sizeof(buffer);
  if(!ReadFile(file,buffer,want,&count,0)||count!=want)return 0;
  for(D i=0;i<count;i++)if(buffer[i]!=payload_start[offset+i])return 0;
  offset+=count;
 }
 return ReadFile(file,buffer,1,&count,0)&&count==0;
}
static void openui(void){if((unsigned long long)ShellExecuteW(0,L"open",url,0,0,1)<=32)die(L"Unable to open the default browser.");}
void mainCRTStartup(void){
 D n=GetEnvironmentVariableW(L"APPDATA",data,N);if(!n||n>=N||!cat(data,L"\\DropBridge"))die(L"Cannot locate AppData.");
 CreateDirectoryW(data,0);if(!copy(urlfile,data)||!cat(urlfile,L"\\runtime\\management-url.txt"))die(L"Path too long.");
 H mutex=CreateMutexW(0,1,L"Local\\DropBridge-R05-Launcher");if(!mutex)die(L"Cannot initialize launcher.");
 B already=GetLastError()==183;
 if(ready()){openui();CloseHandle(mutex);ExitProcess(0);}
 if(already){for(int i=0;i<80;i++){Sleep(150);if(ready()){openui();CloseHandle(mutex);ExitProcess(0);}}die(L"DropBridge is already starting, but its management page is not ready.");}
 if(!copy(exe,data)||!cat(exe,L"\\bin"))die(L"Path too long.");CreateDirectoryW(exe,0);
 if(!cat(exe,L"\\" DAEMON_CACHE_FILE)||!copy(tmp,exe)||!cat(tmp,L".tmp"))die(L"Path too long.");
 D size=(D)(payload_end-payload_start);
 H image=CreateFileW(exe,0x80000000,1,0,3,0x80,0);
 if(image!=INVALID && !matches_payload(image,size)){
  CloseHandle(image);
  image=INVALID;
 }
 if(image==INVALID){
  H f=CreateFileW(tmp,0x40000000,0,0,2,0x80,0);
  if(f==INVALID)die(L"Cannot create the local executable cache.");
  D written=0;
  B ok=WriteFile(f,payload_start,size,&written,0)&&written==size&&FlushFileBuffers(f);
  CloseHandle(f);
  if(!ok){DeleteFileW(tmp);die(L"Could not extract DropBridge. Check available disk space.");}
  if(!MoveFileExW(tmp,exe,1|8)){DeleteFileW(tmp);die(L"Could not update the local executable cache. Close any older DropBridge process.");}
  image=CreateFileW(exe,0x80000000,1,0,3,0x80,0);
  if(image==INVALID||!matches_payload(image,size))die(L"Cached daemon verification failed.");
 }
 DeleteFileW(urlfile);
 if(!copy(cmd,L"\"")||!cat(cmd,exe)||!cat(cmd,L"\" serve --port 0"))die(L"Path too long.");
 si.cb=sizeof(si);
 if(!CreateProcessW(exe,cmd,0,0,0,0x10,0,data,&si,&pi))die(L"The embedded daemon could not start. Check Windows compatibility or missing DLLs.");
 CloseHandle(image);CloseHandle(pi.thread);
 for(int i=0;i<150;i++){if(WaitForSingleObject(pi.process,0)!=WAIT_TIMEOUT)break;if(ready()){openui();WaitForSingleObject(pi.process,0xffffffff);CloseHandle(pi.process);CloseHandle(mutex);ExitProcess(0);}Sleep(100);}
 if(WaitForSingleObject(pi.process,0)==WAIT_TIMEOUT){TerminateProcess(pi.process,1);WaitForSingleObject(pi.process,2000);}CloseHandle(pi.process);
 die(L"The management service did not become ready. Check the daemon console.");
}
