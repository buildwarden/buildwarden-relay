import struct,sys
d=open(sys.argv[1],'rb').read(); o=24; t0=None
while o<len(d):
  s,u,n,_=struct.unpack('<IIII',d[o:o+16]); f=d[o+16:o+16+n]; o+=16+n
  t=s+u/1e6; t0=t0 or t; et=f[12:14].hex(); x=''
  if et=='0800':
    p=f[14:]; h=(p[0]&15)*4; src='.'.join(map(str,p[12:16])); dst='.'.join(map(str,p[16:20])); q=p[h:]
    sp,dp=struct.unpack('>HH',q[:4]); x=f"{src}:{sp}>{dst}:{dp}"
    if p[9]==6: x+=f" tcp fl={q[13]:02x} seq={struct.unpack('>I',q[4:8])[0]} ack={struct.unpack('>I',q[8:12])[0]} win={struct.unpack('>H',q[14:16])[0]} len={struct.unpack('>H',p[2:4])[0]-h-(q[12]>>4)*4}"
    else: x+=" udp"
  elif et=='0806': x='arp op%d %s->%s'%(f[21],'.'.join(map(str,f[28:32])),'.'.join(map(str,f[38:42])))
  print(f"{t-t0:.4f} {n} {et} {f[6:12].hex()} {x}")
