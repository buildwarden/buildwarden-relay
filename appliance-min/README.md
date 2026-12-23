# The minimal relay VM image: a prototype

The appliance (docs/running.md, "The appliance") with everything taken out
that the relay's VM does not need. An experiment beside the appliance: it
changes nothing of it, and nothing depends on it.

## What is in it

- **The kernel**: Alpine Linux's `linux-virt`, of the release `pins.toml`
  names, as that release ships it, unchanged. The appliance has the same.
- **An initramfs of 18 files**: the init, the relay, and the 15 kernel
  modules the image loads with their load order. `build` writes
  `MANIFEST.txt` beside the image: every file, its size, its SHA-256, and
  where the kernel came from.

The appliance's initramfs holds 544 files: Alpine's base system, busybox, a
shell script as init, both iptables programs and their libraries, OpenSSL
and the package manager. None of that is here. There is no shell and no
program but the init and the relay.

| | Appliance | Minimal |
|---|---|---|
| Kernel | 13,505,024 bytes | the same file |
| Initramfs | 7,611,727 bytes, 544 files | 3,335,563 bytes, 18 files |

## The init

`init/` is the VM's first process: about 600 lines of Rust with no
`unsafe`, static, in place of the appliance's shell script. It does what
the script does, in the same order, with the same console lines and the
same refusals:

1. mounts `/dev`, `/proc` and `/sys`;
2. loads the modules (`finit_module`), in the order the build wrote;
3. reads the boot keys from the kernel command line;
4. brings up `lo`, `eth0` (the build link, with no address) and `eth1`
   (the upstream link, with its address and default route), over
   rtnetlink;
5. turns IPv6 off and sets the firewall: one nftables table, sent to the
   kernel as one transaction over netlink (`init/src/firewall.rs` gives
   the rules in nft's own words; they are the script's, with nftables'
   matches in place of iptables');
6. runs the relay as its one child, and powers the machine off when it
   exits.

Not in the prototype: DHCP on the upstream link (`warden.net=dhcp`; the
script uses busybox's client), and the legacy iptables backend (the pinned
kernel has no legacy tables).

## Build and check

```
cargo xtask appliance build       # the pinned kernel and its module image
cargo xtask conformance build     # the static relay, and the suites
appliance-min/build               # target/appliance-min/x86_64/
target/conformance/bin/bw-conformance-<suite> run -target appliance-min/relay-appliance-min-x86_64.toml
```

The second may stop at its container image, after the relay and the
suites are built. The suites run as root.

## Results

2026-12-23, qemu 8.2.2 under emulation (no KVM), on a kernel interface,
at the suites this repository pins:

| Suite | Passed | Failed | Not applicable |
|---|---|---|---|
| relay-claim | 48 | 0 | 7 |
| relay-guest-api | 64 | 0 | 6 |
| collector-outputs | 8 | 0 | 0 |
| collector-inputs | 11 | 0 | 0 |
| bootstrap-config | 7 | 0 | 0 |

From the kernel handing over to the relay's "started" line, the init takes
about 0.15 s under emulation; the kernel's own start is the rest of the
boot.

## The other drivers

The same two files serve qemu, Firecracker and Apple's framework (each
boots a kernel and an initramfs directly; Firecracker and Apple's want the
kernel uncompressed). Hyper-V's generation 2 VMs boot from UEFI: there the
two are bundled into one EFI file on a small VHDX, and the module list
gains the Hyper-V bus and network drivers. Neither is built here yet.
