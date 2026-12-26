# Running the relay

What a user of the `relay` binary, its image and its appliance
sees: how it is launched,
what it refuses, how it exits, what it logs, the ports it serves, and the
replies it words itself. The seam specifications it is held to are
[buildwarden/buildwarden-specs](https://github.com/buildwarden/buildwarden-specs)'
`relay-release-forms` (the launch), `relay-claim` and `relay-guest-api`.

## Launch (the binary `relay`)

```
relay --mode=vm --claim-addr=<address>:<port> --build-if=<name>
relay --mode=container --claim-addr=<address>:<port> --build-if=<name>
WARDEN_CLAIM_TOKEN=<token>
```

The binary runs on Linux only. On any other system it reads its launch values,
and refuses them, as below, and with good ones it refuses to run:
`relay: runs on Linux only` (exit 1).

- `--claim-addr`:
  - accepts `<IPv4>:<port>` or `[<IPv6>]:<port>`, with a port from 1 to 65535;
  - accepts `0.0.0.0` (the oci `{claim}` is `0.0.0.0:8301`);
  - refuses a host name.
- `--build-if` is a Linux interface name of 1 to 15 bytes, with no `/`, NUL or white space, and not `.` or `..`.
- `WARDEN_CLAIM_TOKEN` must be non-empty, valid UTF-8, and of RFC 6750 b64token characters.
- Only the `--name=value` form is accepted. Repeated, positional and unknown arguments are refused. There is no `--help` and no `--version`.
- No other environment variable is read: no `RUST_LOG`, no `*_PROXY`, no `SSL_CERT_*`.

## Launch refusals

They go to stderr. Every problem is reported, each on its own line, then
the usage block. The exit status is 2, and nothing is served.

```
relay: --mode is missing: give --mode=container or --mode=vm
relay: --mode=<v> is not a mode this binary runs: give container or vm
relay: --claim-addr is missing: give --claim-addr=<address>:<port>
relay: --claim-addr=<v> is not <address>:<port> with a port from 1 to 65535
relay: --build-if is missing: <mode> mode takes the build link's interface name
relay: --build-if=<v> is not an interface name
relay: -mode is not an argument: write --mode=<value>
relay: --mode is given twice
relay: unknown argument "<arg>"
relay: WARDEN_CLAIM_TOKEN is not set: the launcher gives the claim token in it
relay: WARDEN_CLAIM_TOKEN is empty
relay: WARDEN_CLAIM_TOKEN holds characters a bearer token may not
usage: relay --mode=container --claim-addr=<address>:<port> --build-if=<name>
       relay --mode=vm --claim-addr=<address>:<port> --build-if=<name>
       with the claim token in WARDEN_CLAIM_TOKEN
```

## Exit statuses

| Status | When |
|---|---|
| 2 | A launch refusal (FORM-29) |
| 1 | The system is not Linux (`relay: runs on Linux only`); the claim listener cannot bind; vm `--build-if` names no interface at start (`relay: --build-if=<name>: no such interface`); `500 relay start failed: ` (CLAIM-50); a listener that dies |
| 0 | SIGTERM or SIGINT after a completion sent with the ledger finished and acknowledged |
| 1 | SIGTERM or SIGINT otherwise, with the reason logged |

A 400, 401, 405 or 409 leaves the relay running and claimable. After completion the relay serves until it is stopped.

## Log

stdout carries nothing. stderr carries one event per line:
`<RFC 3339 UTC with milliseconds> <INFO|WARN|ERROR> <message>`. There is no
level control.

What is logged:
- At start: the version (a release's, or `dev` for a build that is not one), mode, claim address and build interface.
- Each claim refusal and its reason.
- At the claim:
  - the collector (the tunnel, or the URL's host) and the capture mode;
  - the resolvers ("from the claim");
  - the upstream roots, as a count plus each root's SHA-256 fingerprint, or `upstream TLS off (upstream_ca_certs null)`;
  - the relay's address and build link;
  - the addresses the claim excepts from what the relay refuses upstream, `upstream exceptions: <address or network>, ...`, or `upstream exceptions: none`;
  - how long the completion waits for the exchanges in progress, `wait at completion: none`, `wait at completion: up to <n>s` or `wait at completion: until every exchange in progress has ended`;
  - the CA's algorithm (RSA 2048; its leaves' keys are ECDSA P-256), dates and fingerprint.
- Per upstream connection: host, address, port, TLS version, group, suite and verification result. Each 502 and its cause; for an address the relay refuses, `<host> resolves to <address>, which is refused`, followed, when it is outside the build link, by `: a private or local address that upstream_allow does not list`.
- Each handshake refused on 443: no SNI, or past the CA's not-after (once).
- Each resolver that times out or fails. Each collector failure, once per request; an input the collector answers 404 is absent, not failed. A failed ledger stream, as an error.
- At a completion that waits ("At the completion"): `completion: waiting for <k> exchanges in progress`, then `completion: <j> exchanges ended, <m> cut off`.
- At completion: the exit code, and whether the ledger and the completion were delivered.
- A build-facing listener's accept or receive that fails for the moment (out of descriptors or memory, or an error a peer brought), as a warning, tried again after 100 ms; one that fails otherwise, as an error, and the relay exits 1.

Never logged: either token, `Authorization` or `Cookie` values, or any body.

## Ports
- The claim endpoint is TCP at `--claim-addr`, from start until the 200. Only the tunnel stays open after that.
- Build-facing, on the relay's address only: 53/udp, 53/tcp, 80, 443 and 8300.
- In vm mode with a `build_link`: 67/udp on `--build-if`.
- The environment gives the low ports, and `CAP_NET_ADMIN` in vm mode (FORM-36).

## Upstream

In vm mode, whether as the binary or in the
appliance, the relay answers `502 upstream unreachable` to a request
for an address inside its build link, and for a loopback, unspecified,
private (RFC 1918, RFC 4193) or link-local address, 169.254.169.254 or
100.100.100.200 (GUEST-46). A name is refused when any address it resolves to
is. A build that needs one, such as a mirror on the host's LAN, is claimed
with it in `upstream_allow` (CLAIM-56), which opens every port of the
addresses it lists: list the mirror's own address, not its network, which can
hold the host too. The build link is never opened. With no exception in the
claim there is none: not for a resolver of `upstream_dns` or the host of a
`collector_url`, which the relay itself reaches at any address.

In container mode the relay refuses no address: what its container may reach
is its launcher's to bound.

## At the completion

When the build completes, the relay answers every new request it would record
`503 build complete`. The exchanges still in progress then (a download, an
input or an artifact whose opening the ledger holds and whose end it does
not) are waited for as the claim's `trailing_download_timeout_seconds` says
(CLAIM-57, GUEST-61): not at all without the field or at 0, up to that many
seconds, or, at -1, until every one has ended, with no limit of the relay's
own. The wait ends as soon as none is left, and when the ledger's stream
fails. One that ends within it is sent and recorded whole; one whose end the
ledger does not hold by then is cut off: its connection closes before the end
of its response, and the ledger holds its opening and no end. One whose end the
ledger holds, but whose last bytes the build has not taken yet, is not waited
for any longer and not cut off: it may still get them. The ledger is finished,
the collector told and `/exit` answered only after that, a repeated `/exit` or
`/v1/complete` included; the relay's heartbeats go on meanwhile.

## Claim replies the relay words (the prefixes are the spec's)

```
400 invalid claim: upstream_ca_certs is required: a non-empty list of PEM bundles, or null for no upstream TLS
400 invalid claim: upstream_ca_certs: the list is empty; send null for no upstream TLS
400 invalid claim: upstream_ca_certs[<i>] holds no PEM certificate
400 invalid claim: upstream_ca_certs[<i>]: <parse error>
400 invalid claim: the member "<name>" is null
400 invalid claim: not a tunnel upgrade
400 invalid claim: not received in time
400 claim refused: upstream_dns is absent and the relay has no resolver configuration
400 invalid claim: upstream_allow: the list is empty
400 invalid claim: upstream_allow: [<i>] "<entry>" is not an IPv4 address or network
400 invalid claim: upstream_allow: [<i>] "<entry>" is not its own network address
400 invalid claim: upstream_allow: [<i>] "<entry>" is not a private or link-local address
400 invalid claim: upstream_allow: [<i>] "<entry>" is inside the build_link
400 invalid claim: trailing_download_timeout_seconds is not -1, 0 or a positive integer of seconds
400 claim refused: build_link: container mode does not take one
400 claim refused: upstream_allow: container mode does not take one
400 claim refused: --build-if=<name> holds no IPv4 address | holds more than one IPv4 address
400 claim refused: --build-if=<name> holds no IPv4 address and the claim has no build_link | holds more than one IPv4 address and the claim has no build_link
```

An `https` `collector_url`: `500 relay start failed: collector_url: https needs roots this relay does not have`.

## Guest replies the relay adds

Each is text/plain with one line, per GUEST-56. To a `HEAD`, as every reply
of the relay's own (a reserved host's, the control plane's), it is the head
alone, its `Content-Length` the line's (RFC 9112, section 6.3):

| Where | Status | Body | When |
|---|---|---|---|
| Proxy | 502 | `upstream unreachable` | HTTPS under `upstream_ca_certs: null` (recorded) |
| Any recordable | 503 | `ledger unavailable` | After a ledger-stream failure, unrecorded |
| Any recordable | 503 | `build complete` | After completion (D18), unrecorded |
| Proxy | 400 | `not proxied: CONNECT and Upgrade` | O4, recorded |
| Proxy, artifacts, control | 431 | `request header too large` | Head over 1 MiB, unrecorded, connection closed |
| 443 | TLS alert | | No SNI, or past the CA's not-after (logged) |

A recorded response ends only once the ledger holds its close: the relay
records the close, then sends the response's last bytes, so a build that
completes on them has it in its ledger. Of a chunked response those are its last
chunk and all that follows it, held until its trailers and final CRLF have come.
A response still on its way when the build completes and its wait is over ("At
the completion"), or when the ledger's stream fails, is cut short: the connection closes before the response's end. A
response with neither a length nor chunks ends when its connection closes, so
the build cannot tell such a cut from its end.

## Completion `error` values (COLLIN-23)
- `ledger stream failed: <cause>`
- `exit code "<v>" could not be read`
- `the build ran past the relay's CA, valid until <RFC 3339>`

They are joined with `; ` when there are several.

## The image

`image/Dockerfile` makes the image: `FROM scratch`, the binary alone at
`/relay`, mode 0555 and owned by 0:0, entry point `/relay`, no `Cmd`, user
65532:65532. A release carries it for each architecture as the shape
`oci-image/v1` (buildwarden-specs' `relay-shape-oci-image`), the file
`oci-image_<arch>.tar`, which `docker load -i` takes, and pushes the same
image to `ghcr.io/buildwarden/relay` under the release's own tag, an index
of the two architectures:

```sh
docker run --rm --read-only --cap-drop ALL --security-opt no-new-privileges \
  --sysctl net.ipv4.ip_unprivileged_port_start=53 --network <the build network> \
  --env WARDEN_CLAIM_TOKEN ghcr.io/buildwarden/relay:v1.0.0-dev.1 \
  --mode=container --claim-addr=<address>:8301 --build-if=eth0
```

With the container driver: `relay_image = "ghcr.io/buildwarden/relay:<tag>"`.
The `latest` tag and the v0 tags of that package are the Go relay's.

What its launcher gives it, as the shape's document has it:

- the arguments of container mode and `WARDEN_CLAIM_TOKEN`, and nothing else;
  the image's own entry point and user, unchanged;
- in the container's network namespace, the interface `--build-if` names with
  the relay's one IPv4 address, a route upstream, and a claim address the
  claimant reaches; what the container may reach is the launcher's to bound;
- `net.ipv4.ip_unprivileged_port_start` at most 53, so that its ordinary user
  binds 53, 80 and 443: podman's default is 1024, docker's 0. No capability
  and no root;
- a read-only root and no volume: it writes nothing;
- a claim with `upstream_dns` and no `build_link`: the image has no resolver
  configuration (CLAIM-32), and container mode refuses a `build_link`;
- no restart: a relay that exited is never claimed again with its token. The
  launcher stops and removes the container, and keeps its log, the relay's
  standard error.

The claim token is in the container's environment, which whoever can inspect
the host's containers can read.

## The appliance

The relay's Linux appliance for qemu (`appliance/`): a kernel and one
initramfs per architecture, built by `cargo xtask appliance build [-arch
x86_64|aarch64]` from the Alpine release `pins.toml` `[appliance]` names, to
`target/appliance/<arch>/{vmlinuz,initramfs,manifest.json}`. qemu boots the
first two directly, on Linux and on macOS alike: `q35` on x86_64, `virt` on aarch64. Apple's
Virtualization framework boots aarch64's, the same files, on a Mac with Apple
silicon, by its Linux boot loader, and firecracker boots x86_64's, the same
files, as they are (`vmlinuz` is a `bzImage`, which firecracker 1.17.0 and
later take), with `reboot=k`. It has no disk, no
shell and no program but two: its init (`appliance/init`), PID 1, and the
static `relay`, the init's one child. Beside them the initramfs holds the
kernel modules they need, `/lib/modules/load-order` and the empty
directories `/dev`, `/proc` and `/sys`, and nothing else.

CI keeps the image it built and checked as the artifact `appliance-<arch>`,
and a Mac boots that one: it has no image to build (CONTRIBUTING.md, "The
appliance").

A release carries the image of each architecture, with the release's own
binary in it, as the shape `linux-vm/v1`: `linux-vm_<arch>_kernel`,
`linux-vm_<arch>_initramfs` and `linux-vm_<arch>_contents.json`, which are
`vmlinuz`, `initramfs` and `manifest.json` below, `<arch>` being `amd64` or
`arm64`. What a launcher gives the image and may rely on is buildwarden-specs'
[`relay-shape-linux-vm`](https://github.com/buildwarden/buildwarden-specs/tree/program/componentization/relay-shape-linux-vm);
this page says how this image does it.

**`manifest.json`** says what the two files are. Every key is always there.
`cargo xtask appliance check` holds the files to it before it boots them.

| Key | Value |
|---|---|
| `arch` | `x86_64` or `aarch64` |
| `distribution` | `name` and `release`: the Alpine release the kernel is from |
| `kernel` | `file`, `size` and `sha256` of `vmlinuz`; the `package` and `version` of Alpine's kernel; its `source`, the netboot tarball's `url` and `sha256`, the kernel's `path` in it and that file's `path_sha256`; `unpacked`, true where `vmlinuz` is the plain `Image` from inside that file (aarch64) and not the file itself; its `license`; and `source_offer`, the text below |
| `initramfs` | `file`, `size` and `sha256` of `initramfs`; its `directories`; and its `files`, each with its `path`, `size`, `sha256` and `origin`: `buildwarden-relay <version>, <directory>`, `linux-virt <version>, boot/modloop-virt`, or `written by the build` |

**The kernel's source.** The kernel and its modules are Alpine's `linux-virt`,
unchanged but unpacked where Alpine ships them compressed, under the GNU
General Public License, version 2. `source_offer` says so; links Alpine's build
recipe at the release's tag and the upstream files it names, with their
sha256; and offers, in writing, the complete source of the kernel in this
repository's releases, for three years from each. A release's notes have the
same text, whose one home is `appliance/source-offer.txt`. The offer is this
project's, for its own releases: whoever gives an image they built to others
has the licence's terms to meet themselves.

**NICs**, in the order the hypervisor gives them:

| NIC | What |
|---|---|
| `eth0` | The build link. Brought up with no address: the relay addresses it from the claim's `build_link` (CLAIM-37), and refuses a claim without one (`400 claim refused: --build-if=eth0 holds no IPv4 address and the claim has no build_link`, CLAIM-38). |
| `eth1` | The upstream link, addressed as `warden.net` says. The claim address is `<its address>:8301`. |

**Boot keys**, words of the kernel command line (the Go relay's names). A
missing or malformed one stops the boot.

| Key | Value |
|---|---|
| `warden.net` | `dhcp` (default) or `static` |
| `warden.nat_ip` | static: the upstream address, a dotted quad |
| `warden.nat_prefix` | static: its prefix length, 1 to 30 |
| `warden.nat_gw` | static: its gateway, a dotted quad |
| `warden.claim_token` | the claim token, RFC 6750 b64token characters; required |
| `warden.keys` | on the command line alone: `seed`, its one value, says the keys are in the relay seed alone ("The Hyper-V variant"); absent on every other image |
| `warden.seed` | in the relay seed alone: its format, `1` |

`warden.net=dhcp` takes the address, the netmask and the router of a lease and
does not renew it. It first waits, up to 20 s, until the link has a carrier
and sends: the kernel drops a frame sent before that. Then it sends up to 10
DISCOVERs, 2 s apart, then up to 3 REQUESTs, 2 s apart, of the first offer;
when that server refuses or gives no answer, it goes on with the DISCOVERs.
All are one transaction, so a server slower than 2 s is still heard. The boot
stops after 20 s of asking with no server, and after 80 s at most with one
that offers and never leases. A lease without a netmask or a router stops it
too. The server must send its replies to the broadcast address, as the
messages' broadcast flag asks: one sent to the offered address is not
received.

Once the firewall stands, the init announces the upstream address: it sends
one empty UDP datagram from it to the gateway's discard port, 9, and so an
ARP request for the gateway from that address, from which the host and its
switch learn where the address is. Without it a host learns it only when it
first connects to the claim port, and Hyper-V's switch then takes about a
minute. With `warden.net=static` the init first waits, up to 20 s, until the
link sends, as for DHCP. It says `init: nat-if=eth1 announced to its gateway
<gateway>`, or `init: nat-if=eth1 not announced: <reason>`, and a boot that
cannot announce goes on: the host still learns the address, later.

`warden.net=static` needs all three of its keys. `warden.dns`, and any other
`warden.` key, is refused: the relay's resolvers are the claim's
`upstream_dns`. The token is on the command line, as the Go relay's: visible
in the host's process list and the guest's `/proc/cmdline` (BOOT-06).

**Firewall**: the Go relay's rules, unchanged, in nft's words in
`appliance/firewall.nft`. Forwarded traffic is dropped
but established; the build side's TCP 80 and 443 and DNS 53 are redirected
to the relay; from the build side TCP 8301 and ICMP are dropped and 8300
accepted; the upstream side is masqueraded, and on it only established
traffic (replies to the relay's own connections and their ICMP errors) and
new TCP 8301, the claim, are accepted, and every other new flow is dropped,
so from the upstream network the appliance answers nothing but its claim
port, and that only until the claim (GUEST-57: another build's relay may
share the upstream network). IPv6 is disabled before a link is up.

The init sends the rules to the kernel's nf_tables itself, in one
transaction: all of them are in force or none is. When the kernel refuses
one, the boot stops and no relay starts. `cargo xtask appliance
check-firewall` holds the init's rules to the file and probes what they let
through; no conformance case checks them, since no specification rule says
them.

**Console** (`ttyS0` on x86_64, `ttyAMA0` on aarch64, and `hvc0`, a virtio
console, under Apple's Virtualization framework): `init: <step>`
lines, then the relay's own log (Log, above); last,
`init: relay exited (<status>)`, a relay ended by a signal as 128 plus the
signal. A boot that stops says `init: stopped: <reason>`. Either way the VM
then ends: a relay that exits is not started again, and is never claimable
again.

**How the VM ends.** It powers off where the kernel can power the machine
off, and is reset where it cannot. The kernel's last console line says which:
`reboot: Power down` or `reboot: Restarting system`. Which it can is what the
kernel's log says at boot, read by the init before the boot's first step:

| Machine | The kernel reports | The VM |
|---|---|---|
| x86_64 with ACPI's S5 state (qemu's `q35`, Hyper-V) | `ACPI: PM: (supports ... S5)` | powers off |
| aarch64 with PSCI 0.2 or later (qemu's `virt`, Apple's Virtualization framework) | `psci: PSCIv<n>.<m> detected in firmware.` | powers off |
| Neither: x86_64 with no ACPI, or ACPI and no S5 (Firecracker) | no such line | is reset |

A machine that can power off is never reset: there a reset starts the VM
again, which would offer its claim a second time with the same token. A
launcher of a machine with no power-off passes `reboot=k` on the command line,
the keyboard controller's reset, which is the one Firecracker has, and ends the
VM on a reset: Firecracker exits on it, and qemu with `-no-reboot`. Without
`reboot=k`, the kernel's other resets fail there and it halts, and the VM
stays up. A boot that stops before the init knows which machine it is on, at a
mount or because the log does not read or has lost its first records, is never
reset: it takes the power-off, and a machine that has none halts and stays up
until its launcher stops it.

The shape `linux-vm/v1` allows both ends (LINUXVM-25): a machine that can power
off, and an x86_64 one with no S5 state, whose launcher must give `reboot=k`,
end the VM at its first reset and never let it boot again.

The reasons that are not a boot key's:

| `init: stopped: ` | When |
|---|---|
| `loading <module>: <error>` | a kernel module does not load |
| `no eth0 and eth1 after 10 s: ...` | the VM has fewer than two NICs |
| `<what>: <error>` | a mount, a link, an address, a route or a kernel setting |
| `reading the kernel's log, /dev/kmsg: <error>` | the log does not read, or has lost its first records |
| `eth1 is up and cannot send after 20 s: its carrier is <0 or 1> and its state <operstate>` | with `warden.net=dhcp`, the upstream link has no carrier: its other end is down |
| `no DHCP lease on eth1 (warden.net=dhcp)` | no server gives a lease in 10 DISCOVERs |
| `the DHCP lease on eth1 has no netmask`, `... no router` | the lease lacks one |
| `firewall: <rule or chain>: <error>` | the kernel refuses the rules |
| `cannot run /sbin/relay: <error>` | the relay does not start |

### The Hyper-V variant

Hyper-V's generation 2 VMs boot only from UEFI, and give the host no
per-boot kernel command line. So the variant, x86_64 alone, is the same
kernel, init and relay in one UEFI file on a small disk, built on Linux by
`cargo xtask appliance build -platform hyperv` to
`target/appliance/x86_64-hyperv/` (CONTRIBUTING.md, "The Hyper-V variant"):

| File | What |
|---|---|
| `initramfs` | the common one's files and `appliance/modules-hyperv`'s modules, loaded after the common ones, in its order: `hv_utils` (the clock from the host's, its heartbeat and an orderly shutdown), `hv_storvsc` (the SCSI controller the seed's CD is on), `sr_mod` and `isofs`, with what they need. `hv_vmbus` and `hv_netvsc` are built into the kernel. |
| `BOOTX64.EFI` | the UKI: Alpine's `systemd-efistub` stub with the sections `.osrel`, `.cmdline`, `.initrd` (this initramfs) and `.linux` (the common `vmlinuz`, byte for byte) |
| `appliance.vhdx` | a fixed VHDX: GPT, one 64 MiB FAT32 EFI system partition holding `\EFI\BOOT\BOOTX64.EFI` alone, as the hyperv driver's own disk is laid out |
| `manifest.json` | the common manifest's keys, and `uki` (`file`, `size`, `sha256`, `cmdline`, and `stub`: `package`, `version`, `source` with `url`, `sha256`, `path` and `path_sha256`, its `license`, and `source_offer`, the text below) and `disk` (`file`, `size`, `sha256`, `format` `vhdx-fixed`, `esp_mib` 64) |

Its command line is fixed: `console=ttyS0 quiet warden.keys=seed`. No
`panic=`: a panic halts the VM, since a VM that resets is started again,
and its second boot would offer a claimable relay with the same token. A
halted VM is the driver's timeout, with the console as the evidence. The VM
needs Secure Boot off (the UKI is not signed, as the driver's disk is not)
and the Time Synchronization integration service on: with it off, nothing
corrects the firmware's clock, which Hyper-V keeps in local time. Its
console is COM1, `ttyS0`.

It is not of the shape `linux-vm/v1`, whose machine boots the kernel and the
initramfs directly with the keys on its command line. A release carries it,
with the release's own amd64 binary in it, as a shape of its own,
`hyperv-vm/v1`: `hyperv-vm_amd64_disk.vhdx` and `hyperv-vm_amd64_contents.json`
are `appliance.vhdx` and `manifest.json` above. What a launcher gives the
image and may rely on is buildwarden-specs'
[`relay-shape-hyperv-vm`](https://github.com/buildwarden/buildwarden-specs/tree/program/componentization/relay-shape-hyperv-vm);
this page says how this image does it. A generation 2 VM can power off, and
the variant ends as "How the VM ends" says.

**The stub's source.** The stub is Alpine's `systemd-efistub`, part of systemd,
under the GNU Lesser General Public License, version 2.1 or later. Its
`source_offer` says so; links Alpine's build recipe at the commit the package's
own metadata names, which is that very build's whether Alpine has made a release
since or not, and the upstream file the recipe names, with its sha256; and
offers the stub's source in writing, for three years from each release, on the
terms the kernel's is offered ("The kernel's source", above). A release's notes
have the same text, whose one home is `appliance/stub-source-offer.txt`. The
build refuses a package that says it is of another recipe or under another
licence, or that names no commit.

**The relay seed** is where its keys are, as the hyperv driver writes it for
every build: an ISO 9660 CD with the Joliet extension and the volume label
`WARDENRELAY`, on the VM's SCSI controller before it starts, holding one file,
which Joliet names `warden-relay.conf` (ISO 9660's own names cannot: without
Joliet it is `WARDEN_R.CON`, and the CD holds no `warden-relay.conf`), of one
`warden.<key>=<value>` to a line: the boot keys above, `warden.seed=1`
among them. Every word of it is a key, read and refused as on the command
line. With `warden.keys=seed` the init waits up to 10 s for the CD as
`/dev/sr0`, checks its label in its primary volume descriptor, mounts it
read-only, reads the file, at most 4 KiB, and unmounts it, all before any
link is up; then it reads the keys from it alone, and any other `warden.`
word on the command line stops the boot. The token is in the seed, never on
the command line: visible to whoever can read the host's file, and to the
guest's init and relay. `warden.net=dhcp` stays the default, but Hyper-V's
NAT has no DHCP server: a seed names a static upstream there, as the driver's
does.

The console says `init: keys from the relay seed: <names>` where the common
image says `init: keys: <names>`. The seed's stops:

| `init: stopped: ` | When |
|---|---|
| `no relay seed (WARDENRELAY): no CD after 10 s` | no `/dev/sr0` |
| `no relay seed (WARDENRELAY): the CD's label is <label>` | another label; `none: it has no ISO 9660 primary volume descriptor` when it has none |
| `no relay seed (WARDENRELAY): the CD does not mount: <error>` | the kernel refuses the mount |
| `no relay seed (WARDENRELAY): the CD holds no warden-relay.conf` | the file is not there |
| `no relay seed (WARDENRELAY): warden-relay.conf is over 4 KiB` | the file is longer |
| `no relay seed (WARDENRELAY): no warden.seed=1` | the file has no `warden.seed` |
| `warden.seed=<v> from the relay seed: want 1` | another format |
| `<key> is not a boot key` | a word of the seed that is not one, named by its key alone, `warden.keys` among them |
| `<key> on the kernel command line: with warden.keys=seed the relay seed alone carries the boot keys` | a key beside `warden.keys=seed` |
| `warden.keys=<v>: want seed` | another value |
| `warden.seed is a key of the relay seed, not of the kernel command line` | `warden.seed` on a command line without `warden.keys=seed` |

## Target files (relay `conformance/targets/`)

```toml
# relay-vm.toml
role = "relay"
os = ["linux"]
launcher = "exec"
[exec]
argv = ["../../target/conformance/relay", "--mode=vm", "--claim-addr={claim}", "--build-if={build_if}"]
env = { WARDEN_CLAIM_TOKEN = "{token}" }
[relay]
mode = "vm"
link = "ip"
build_link = { prefix = "10.100.0.0/30", relay = "10.100.0.1", guest = "10.100.0.2" }
no_resolver_config = true
token_required = true

# relay-container.toml: argv --mode=container, --claim-addr={claim}, --build-if={build_if};
#   [relay] mode = "container", link = "ip", address_by_launcher = true, no_resolver_config, token_required
# relay-oci.toml: launcher = "oci", [oci] runtime = "docker", image = "buildwarden-relay:conformance",
#   args as relay-container, the same env and [relay]

# relay-appliance-x86_64.toml (relay-appliance-aarch64.toml: qemu-system-aarch64, virt, ttyAMA0)
role = "relay"
os = ["linux"]
launcher = "qemu"
[qemu]
binary = "qemu-system-x86_64"
machine = "q35"
kernel = "../../target/appliance/x86_64/vmlinuz"
initrd = "../../target/appliance/x86_64/initramfs"
memory_mib = 512
append = "console=ttyS0 quiet panic=-1 warden.net=static warden.nat_ip={upstream_addr} warden.nat_prefix={upstream_prefix} warden.nat_gw={upstream_gw} warden.claim_token={token}"
ready = "relay .* started: mode vm, "
[relay]
mode = "vm"
link = "ip"
build_link = { prefix = "10.100.0.0/30", relay = "10.100.0.1", guest = "10.100.0.2" }
pre_claim_address = false
no_resolver_config = true
token_required = true

# relay-appliance-aarch64-vz.toml: as the appliance's, but os = ["darwin"], link = "frames",
#   kernel_interface = true, console=hvc0, and for [qemu]
launcher = "vz"
[vz]
runner = "../../target/conformance/bin/vzrun"

# relay-appliance-x86_64-firecracker.toml: as the appliance's, but for [qemu]
launcher = "firecracker"
[firecracker]
binary = "../../target/conformance/bin/firecracker"
append = "console=ttyS0 reboot=k quiet panic=-1 warden.net=static ..."
```
