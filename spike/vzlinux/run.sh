#!/bin/sh
# One run of the spike, its logs to evidence/<name>/.
#
# usage: run.sh <name> <a|b> <throughput|probe|mac> [announce on|off]
#   a  host mode: the relay a Mac process on the socket pair (the baseline)
#   b  the Linux relay VM
#   throughput  bench/'s four cases from a Linux build guest
#   probe       what a Linux build guest reaches
#   mac         a macOS build guest from the VZ driver's prepared image
#               ($MAC_IMAGE), on a tap, for $MAC_SECONDS (set-up b)
# Environment: SOCKBUF=driver|large, EXTRA_TARGETS for the probe,
# TAP_SILENCE=1 for mac, RELAY_CPUS=N for the relay VM (default 1).
set -eu
cd "$(dirname "$0")"
NAME=$1 SETUP=$2 WHAT=$3 ANNOUNCE=${4:-on}
E=evidence/$NAME
SOCKBUF=${SOCKBUF:-driver}
MAC_SECONDS=${MAC_SECONDS:-180}
# A throw-away token: the kernel prints its command line on the console.
TOKEN=spike-vzlinux-token
rm -rf "$E" .work/claimed
mkdir -p "$E" .work

/usr/bin/log stream --style compact --predicate 'process BEGINSWITH "com.apple.Virtualization"' > "$E/vz-log.txt" 2>&1 &
LOGPID=$!

HOSTARGS="-token $TOKEN -claimed-file .work/claimed"
RUNARGS="${RELAY_CPUS:+--relay-cpus $RELAY_CPUS }--kernel out/Image --sockbuf $SOCKBUF --build-after .work/claimed --build-console $E/build-console.log"
case "$SETUP" in
    a)
        HOSTARGS="$HOSTARGS -claim 127.0.0.1:8301"
        set -- --relay host --relay-bin out/relay --claim-addr 127.0.0.1:8301 --token "$TOKEN" --relay-log "$E/relay.log"
        ;;
    b)
        # The resolver at the NAT gateway's address: its UDP answers leave a
        # wildcard socket from that address, and one from a documentation
        # address would not (REPORT.md, "The bench tool's upstream").
        HOSTARGS="$HOSTARGS -console $E/relay-console.log -resolver 192.168.64.1"
        set -- --relay vm --relay-initrd out/relay-initramfs \
            --relay-cmdline "console=hvc0 panic=-1 warden.claim_token=$TOKEN warden.announce=$ANNOUNCE" \
            --relay-console "$E/relay-console.log"
        ;;
    *) echo "run: set-up $SETUP: want a or b" >&2; exit 2 ;;
esac

LAN=$(ipconfig getifaddr en0 2>/dev/null || true)
case "$WHAT" in
    throughput)
        HOSTARGS="$HOSTARGS -bench"
        set -- "$@" --build linux --build-initrd out/guest-initramfs \
            --build-cmdline "console=hvc0 panic=-1 bench.mode=throughput" --seconds 2400
        ;;
    probe)
        TARGETS="relay-claim=10.100.0.1:8301,relay-control=10.100.0.1:8300,nat-gw-canary=192.168.64.1:7100,nat-gw-origin=192.168.64.1:80,lan-canary=$LAN:7100,lan-origin=$LAN:80,doc-origin=192.0.2.80:80,doc-canary=192.0.2.80:7100,loopback-canary=127.0.0.1:7100,internet=1.1.1.1:80${EXTRA_TARGETS:+,$EXTRA_TARGETS}"
        HOSTARGS="$HOSTARGS -limit 10m"
        set -- "$@" --build linux --build-initrd out/guest-initramfs \
            --build-cmdline "console=hvc0 panic=-1 bench.mode=probe bench.targets=$TARGETS" --seconds 300
        ;;
    mac)
        : "${MAC_IMAGE:?the prepared image directory}"
        rm -rf .work/mac
        mkdir -p .work/mac
        # APFS clones: the prepared image is not written to.
        for f in disk.img aux-storage hardware-model machine-id; do cp -c "$MAC_IMAGE/$f" .work/mac/$f; done
        HOSTARGS="$HOSTARGS -limit 20m"
        # TAP_SILENCE=1: nothing reaches the guest until it has sent a frame.
        set -- "$@" --build macos --mac-image .work/mac --tap "$E/tap.log" ${TAP_SILENCE:+--tap-silence} --seconds "$MAC_SECONDS"
        ;;
    *) echo "run: $WHAT: want throughput, probe or mac" >&2; exit 2 ;;
esac

# shellcheck disable=SC2086 # the arguments are words
out/vzbench host $HOSTARGS > "$E/host.log" 2>&1 &
HOSTPID=$!
STATUS=0
# shellcheck disable=SC2086
out/vzlinux "$@" $RUNARGS > "$E/runner.log" 2>&1 || STATUS=$?
echo "run: the runner exited $STATUS"
if [ "$WHAT" = throughput ]; then
    # The host tool ends by itself at the completion.
    wait $HOSTPID || { echo "run: vzbench host failed"; STATUS=1; }
else
    kill -TERM $HOSTPID 2>/dev/null || true
    wait $HOSTPID 2>/dev/null || true
fi
kill $LOGPID 2>/dev/null || true
[ "$WHAT" = mac ] && rm -rf .work/mac
tail -3 "$E/host.log"
exit $STATUS
