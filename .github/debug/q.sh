#!/bin/sh
exec qemu-system-x86_64 "$@" -qmp unix:/tmp/qmp,server=on,wait=off -object filter-dump,id=f0,netdev=n0,file=/tmp/n0.pcap -object filter-dump,id=f1,netdev=n1,file=/tmp/n1.pcap
