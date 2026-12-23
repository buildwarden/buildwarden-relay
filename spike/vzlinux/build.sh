#!/bin/sh
# Builds what the spike runs, on the Mac: the darwin/arm64 relay, the runner
# (ad-hoc signed, com.apple.security.virtualization alone), vzbench for the
# Mac and for the Linux guest, and the build guest's initramfs.
#
# The appliance itself (Image and initramfs) is built on Linux, by
# `cargo xtask appliance build` on aarch64: give its directory as $APPLIANCE
# (default .work/appliance). REPORT.md says how this spike's was built.
set -eu
cd "$(dirname "$0")"
ROOT=$(cd ../.. && pwd)
APPLIANCE=${APPLIANCE:-$PWD/.work/appliance}
export PATH="/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
mkdir -p out .work

[ -f "$APPLIANCE/vmlinuz" ] && [ -f "$APPLIANCE/initramfs" ] || {
    echo "build: no appliance at $APPLIANCE (vmlinuz, initramfs)" >&2
    exit 1
}

echo "build: the darwin/arm64 relay"
(cd "$ROOT" && cargo build --locked --release -p relay-native)
cp "$ROOT/target/release/relay" out/relay

echo "build: the runner"
swiftc -O -o out/vzlinux runner/main.swift -framework Virtualization
codesign -s - -f --entitlements runner/vzlinux.entitlements out/vzlinux
codesign -d --entitlements - out/vzlinux 2>&1 | grep -i -A1 "key" || true

echo "build: vzbench"
(cd bench && CGO_ENABLED=0 go build -o ../out/vzbench . &&
    CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -o ../.work/vzbench-linux-arm64 .)

echo "build: the build guest's initramfs"
# The appliance's initramfs with the guest's init and vzbench laid over it:
# the kernel unpacks concatenated archives in order, the later files winning.
rm -rf .work/overlay
mkdir -p .work/overlay/sbin
cp guest/init .work/overlay/init
cp .work/vzbench-linux-arm64 .work/overlay/sbin/vzbench
(cd .work/overlay && bsdtar -cf - --format newc --uid 0 --gid 0 init sbin/vzbench) | gzip -9 > .work/overlay.cpio.gz
cat "$APPLIANCE/initramfs" .work/overlay.cpio.gz > out/guest-initramfs
cp "$APPLIANCE/vmlinuz" out/Image
cp "$APPLIANCE/initramfs" out/relay-initramfs
shasum -a 256 out/Image out/relay-initramfs out/guest-initramfs out/relay out/vzlinux out/vzbench
