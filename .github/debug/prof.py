import socket,json,sys,re,collections,subprocess,time,bisect
s=socket.socket(socket.AF_UNIX); s.connect('/tmp/qmp'); f=s.makefile('rw')
f.readline(); 
def c(x,**a):
    f.write(json.dumps({"execute":x,"arguments":a})+"\n"); f.flush()
    while True:
        r=json.loads(f.readline())
        if 'return' in r or 'error' in r: return r
c('qmp_capabilities')
out=c('human-monitor-command',**{'command-line':'info registers'})['return']
ips=[]
n=int(sys.argv[2])
for i in range(n):
    o=c('human-monitor-command',**{'command-line':'info registers'})['return']
    ips.append(int(re.search(r'RIP=([0-9a-f]+)',o).group(1),16)); time.sleep(0.004)
syms=[]
for l in subprocess.run(['nm','-C',sys.argv[1]],capture_output=True,text=True).stdout.splitlines():
    p=l.split(' ',2)
    if len(p)==3 and p[0] and p[1] in 'tTwW': syms.append((int(p[0],16),p[2]))
syms.sort(); ks=[a for a,_ in syms]
print(hex(min(ips)),hex(max(ips)))
base=int(sys.argv[3],16) if len(sys.argv)>3 else min(ips)&~0x1fffff
cnt=collections.Counter()
for ip in ips:
    i=bisect.bisect(ks,ip-base)-1
    cnt[syms[i][1] if i>=0 and ip-base-syms[i][0]<200000 else hex(ip)]+=1
for k,v in cnt.most_common(25): print(v,k[:150])
for cmd in ['info registers','info lapic','info pic','info irq','info status']:
    print(cmd); print(c('human-monitor-command',**{'command-line':cmd})['return'][:3500])
