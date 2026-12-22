#!/bin/bash
# Temporary: finds where the unikernel stops under KVM. Removed with its step.
R=$PWD; chmod +x .github/debug/q.sh
sed -e 's#^binary.*#binary = "'$R'/.github/debug/q.sh"#' conformance/targets/relay-unikernel-x86_64.toml > conformance/targets/zz-debug.toml
C="on port 80 a request for another host, in origin or absolute form, over HTTP/1.1 or HTTP/1.0, is proxied to it over HTTP"
for i in 1 2 3 4 5 6; do
  rm -f /tmp/qmp
  target/conformance/bin/bw-conformance-relay-guest-api run -target conformance/targets/zz-debug.toml -case "$C" > /tmp/out.$i 2>&1 & p=$!
  sleep 6
  if kill -0 $p 2>/dev/null; then echo "=== run $i is stuck"; timeout 20 python3 .github/debug/prof.py target/unikernel/x86_64/relay 400; fi
  wait $p; tail -1 /tmp/out.$i
  if grep -q '^fail' /tmp/out.$i; then grep INFO /tmp/out.$i; for n in 0 1; do echo "== n$n"; python3 .github/debug/pcap.py /tmp/n$n.pcap | tail -45; done; fi
done
rm conformance/targets/zz-debug.toml
exit 1
