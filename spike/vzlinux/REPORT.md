# Spike: a Linux relay VM on VZ, measured against host mode

**Question.** On an Apple Silicon Mac, can BuildWarden's relay run as the
Linux appliance under Apple's Virtualization framework (VZ) in place of
today's host-mode relay process, and what does it cost in throughput?

**Host.** Mac17,7 (Apple M5 Max, 18 cores, 128 GB), macOS 27.2.1 (26B131),
Swift 6.4.2. Everything ran as uid 501 with no sudo, no system-setting
change, and no entitlement but `com.apple.security.virtualization` (ad-hoc
signed). Relay and appliance are `program/componentization` at 3b74434 plus
this branch's `appliance/` changes. Measured on 2026-12-23.

## Verdict

**Set-up B works.** The unchanged aarch64 appliance boots under
`VZLinuxBootLoader` with both ends of the socket pair as file-handle NICs,
takes its DHCP lease on VZ NAT, is claimed over NAT, leases an address to a
Linux and to a macOS build guest, and carries bench/'s whole workload with a
ledger that holds every byte. Nothing in `crates/` had to change.

**It is worth pursuing, with three things to settle first:**

1. **Throughput is not the obstacle.** With one CPU the relay VM matches host
   mode on a single connection and is 3.3 to 3.7 times slower on eight
   connections at once; with four CPUs it is within 16 % of host mode there
   and faster on one connection. Small requests cost about 30 %.
2. **A vm-mode relay proxies to the Mac itself.** Through the relay, the
   build reached listeners of the Mac on its NAT gateway address, its LAN
   address and a loopback alias, on any port. Host mode refuses all three.
   This is the isolation cost of B and needs a decision before B replaces A.
3. **The claim over NAT is subject to macOS's Local Network privacy.** The
   first claim from an unsigned tool was dropped by the kernel for 30 s.

**A finding about today's host mode, outside the question:** with the socket
pair's buffers left at the system defaults, as the VZ driver leaves them,
host mode stalled on the first large transfer, twice out of two. See
"Host mode stalls on default socket buffers".

## Throughput

bench/README.md's four cases: one warm-up, then five runs; a cell is the
median with the lowest and highest. MiB/s, or requests a second for Small.
The build guest is a Linux VM with **one CPU** in every row (the appliance's
kernel, `guest/init`, `vzbench guest`). The origin, resolver, collector and
claimant run on the Mac (`vzbench host`) and share its CPUs. Capture mode
`none`. After every row the ledger verified and held exactly the bytes of all
24 runs.

| Set-up | Relay CPUs | Socket buffers | HTTP | HTTPS | HTTPS x 8 | Small |
|---|---|---|---|---|---|---|
| A, host mode | all 18 (a process) | driver default (2048 / 4096) | **stalled** | not reached | not reached | not reached |
| A, host mode | all 18 (a process) | large (256 KiB / 1 MiB) | 254.4 (253.9–256.5) | 242.5 (242.0–243.8) | 858.3 (849.4–865.1) | 7602 (7552–7611) |
| B, relay VM | 1 | driver default | 258.3 (255.6–258.6) | 237.1 (236.0–237.7) | 230.5 (229.7–231.8) | 5360 (5354–5407) |
| B, relay VM | 1 | large | 294.2 (290.0–294.4) | 266.4 (264.4–266.9) | 257.1 (254.3–258.8) | 5425 (5342–5433) |
| B, relay VM | 4 | large | 324.8 (323.2–325.2) | 294.4 (294.0–294.7) | 718.5 (688.5–734.9) | 4563 (4553–4581) |

Evidence, in order: `a-throughput-driver-sockbuf-stalled` and
`a-throughput-driver-sockbuf-2`, `a-throughput-large-sockbuf`,
`b-throughput`, `b-throughput-large-sockbuf`,
`b-throughput-4cpu-large-sockbuf` (each `build-console.log` has every run).

Reading it:

- The brief's comparison is row 2 against row 3 or 4. The single-connection
  cases are bounded elsewhere (the one-CPU guest, or the origin), so they say
  little about the relay; HTTPS x 8 and Small do.
- The 4-CPU row is one extra run, not asked for, to see whether the 1-CPU
  figure is the VM or the CPU count. It is mostly the CPU count. Small got
  slower with four CPUs; not investigated.
- These are not comparable with bench/'s own tables: there the harness is the
  build environment, here it is a VM, and the ledger is checked once at the
  end rather than after each run.

### Host mode stalls on default socket buffers

`run.sh` leaves the pair's buffers alone by default, as
`buildwarden-driver-vz` does (`NewVirtualNetwork` sets none, and neither does
the relay on fd 3): `SO_SNDBUF` 2048 and `SO_RCVBUF` 4096 here. In set-up A
the guest took its lease and read the CA, then the first 256 MiB transfer
stopped: the relay held unread upstream data, every process sat at 0 % CPU,
and nothing moved for over three minutes, in both attempts. With 256 KiB /
1 MiB on both ends the same run completed. Set-up B did not stall on the
defaults (both ends are then VZ's).

Not investigated further: I did not find which end's buffer matters, nor
whether a macOS guest stalls the same way. It is reported because it is the
driver's configuration, and worth a look whatever happens to B.

## macOS build guest: link-up and DHCP (set-up B)

The guest is the VZ driver's prepared image `macos-0181f7e0b146845c` (the
active one), booted from APFS clones with the driver's device set, 4 CPUs and
8 GiB. A tap in the runner sat between the two ends of the link and logged
every frame; times are seconds after the build VM started. One run each.

| Run | Before the guest's first frame, the link carried | Guest's first frame | DHCP ACK | First DNS query to the relay |
|---|---|---|---|---|
| `b-mac-announce-on` | gratuitous ARP every ~0.5 s | 4.06 | 5.07 | 7.85 |
| `b-mac-announce-off` | 3 IPv6 frames from the relay's kernel at its boot | 3.97 | 5.00 | 7.78 |
| `b-mac-silent-link` (announce off, tap drops everything toward the guest until it speaks) | nothing | 4.05 | 5.97 | 7.62 |

**The guest sees the link up and takes its lease in all three, in about the
same time.** On this host and image the announce made no difference: the
guest sent its DHCP DISCOVER on a link that had carried nothing at all. The
premise that a macOS guest holds its link down until a frame arrives did not
reproduce here; it may hold for other macOS versions or for a file-handle
NIC whose peer is not VZ, neither of which was tried.

"Sees the link up" is inferred from the tap (the guest sends DHCP, then ARP
and DNS to the relay); nothing was read from inside the guest.

## Checks

| Check | Result | Evidence |
|---|---|---|
| Linux's virtio-net on the file-handle NIC | **pass**. Carrier at once on both VMs; 3.4 million frames received by the guest in one run with 0 dropped and 0 errors; no stall with 2048 / 4096 buffers. VZ's log shows no device error. | `b-throughput/build-console.log`, `vz-log.txt` |
| `console=hvc0` | **pass**. `virtio_console` is built into Alpine 3.25's `virt` kernel, so the line added to `appliance/modules` loads nothing. | `b-*/relay-console.log` |
| DHCP on VZ NAT from `udhcpc` | **pass**. A lease in `192.168.64.0/24` every boot; the relay's start line comes about 0.35 s after the VM starts. | `init: nat-if=eth1 ...` in each console |
| The claim over NAT | **pass**, 200 in 3 to 5 ms, once Local Network access was allowed (next row). | `b-*/host.log` |
| Local Network permission | **triggered**. The first claim got `no route to host` for 30 s; the kernel logged 121 lines of `tcp drop outgoing ... interface: bridge100 ... reason: NECP`, error 65, for `vzbench`. Apple's own `nc`, `curl` and `python3` connected at the same moment. Later runs connected, so access was granted in between; **I could not see whether a prompt was shown or who answered it** (the session has no view of the screen). The process that connected was `vzbench`, not the runner. | `local-network/` |
| From the build guest, only the relay answers | **pass** directly: every address and port but the relay's own timed out or was the relay's redirect (below). ICMP to anything: no answer. DNS to any address is answered by the relay. The claim port 8301: timeout. | `b-probe/build-console.log` |
| What the build reaches through the relay | **named, not fixed**: see below. | `b-probe`, `a-probe` |

### What the build reaches through the relay

`vzbench probe` in the guest dialed each target directly and then asked the
relay's port 80 for it by address. A "canary" on the Mac's port 7100 is a
listener that is no part of the upstream.

| Target | B, directly | B, through the proxy | A, through the proxy |
|---|---|---|---|
| Mac, NAT gateway `192.168.64.1:7100` | timeout | **200, the canary's line** | 502 |
| Mac, NAT gateway `192.168.64.1:80` | (redirected to the relay) | **200** | 502 |
| Mac, LAN address `10.0.0.27:7100` | timeout | **200, the canary's line** | 502 |
| Mac, loopback alias `192.0.2.80:7100` | timeout | **200** | 200 (a public-range address) |
| Mac, `127.0.0.1:7100` | refused | 502 | 502 |
| The relay's own `10.100.0.1:8301`, `:8300` | timeout; 8300 answers | 502 "refused" | 502 |
| Internet `1.1.1.1:80` | (redirected to the relay) | 301 | 301 |

So in B the Mac's listeners on its NAT gateway address, its LAN address and
any other address it holds are reachable from the build on **any port**,
through the proxy, with the relay VM's NAT address as the peer. Other hosts
on the Mac's LAN were not probed but nothing suggests they differ. The
appliance's firewall is not involved: these are the relay's own upstream
connections. Host mode refuses private addresses (GUEST-46) and answered 502.

## Judgement calls

- **The announce uses the frame path's settings, because no Hyper-V announce
  exists where I could read.** `buildwarden-driver-hyperv` (`main`,
  `program/componentization`, including `tools/relay-disk/init`) and
  `buildwarden`'s `tools/relay-vm/init` have no ARP announce. The only
  existing scheme is GUEST-5's: gratuitous ARP reply, broadcast, every 500 ms
  for 60 s, which the Go relay's frame path and `vz-image-prep` also use. The
  init does that with busybox `arping -A` once the claim has addressed
  `eth0`; the measured period is about 0.51 s, 120 frames. It is a second,
  short-lived child of the init.
- **`warden.announce=on|off`** is a new boot key (default on), added so that
  step 5 could compare. Given the result above, the announce may not be
  needed at all; drop both if so.
- **The appliance was not built on the Mac.** `cargo xtask appliance build`
  refuses anything but Linux. It was built on Linux x86_64 by the unmodified
  xtask compiled for aarch64 and run under qemu-user, and carried to the Mac
  on the branch `claude/relaxed-franklin-lipo0b` (commit 9e11440, with
  sha256s). That branch is transport only: delete it.
- **Socket buffers**: both sizes are reported, since the default stalled A.
- **The token is a fixed throw-away**, because the kernel prints its command
  line on the console and the consoles are evidence.
- **The bench tool's upstream.** macOS lets an unprivileged process bind low
  ports on the wildcard address only, so `vzbench host` listens on ports 53,
  80, 443 and 7100 of every address of the Mac while a run lasts. For B the
  resolver is the NAT gateway address, since UDP answers from a wildcard
  socket to a documentation address did not reach the relay VM; for A the
  tool also listens on the ports this Mac's pf redirects the documentation
  addresses to (10053, 10080, 10443). While it holds port 53, the NAT's own
  DNS proxy (mDNSResponder) cannot bind it; the relay VM does not use it.
- **One image for qemu and VZ** holds: the same initramfs booted under qemu
  (`virt`, `ttyAMA0`) and VZ (`hvc0`), with no hypervisor detection.

## Not attempted

- Link-up with a macOS guest in set-up A: not asked for.
- More than one run of each macOS case, and other macOS guest versions.
- Whether a signed runner making the claim itself is prompted for Local
  Network access: the claim came from the bench tool.
- The cause of the host-mode stall.

## Reproducing

```sh
APPLIANCE=<dir with vmlinuz and initramfs> ./build.sh
./run.sh b-throughput b throughput
SOCKBUF=large ./run.sh a-throughput-large-sockbuf a throughput
./run.sh b-probe b probe
MAC_IMAGE=~/.cache/warden/images/<image> ./run.sh b-mac-announce-off b mac off
```

`runner/main.swift` is the VZ runner, `bench/` is `vzbench`, `guest/init` the
Linux build guest's init. Each run's logs are in `evidence/<name>/`:
`runner.log`, `host.log`, the consoles, `tap.log` for the macOS runs, and
`vz-log.txt`, VZ's own log stream.
