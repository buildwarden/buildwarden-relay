# The relay's rules

The rules the relay is held to, each with the check that holds it here. They
came from buildwarden's `docs/development/relay.md` and keep their numbers and
their meaning. RELAY-05, the versioned documents of the ledger's format and its
metadata schemas, is not here: it is with those documents, in buildwarden-specs
([`build-ledger/README.md`](https://github.com/buildwarden/buildwarden-specs/blob/program/componentization/build-ledger/README.md)).
[`conformance/README.md`](../conformance/README.md) says which version of each
the relay is held to.

The relay is on the path of every byte of build traffic, so any change to it is
a change to a security boundary (GLOBAL-06). The rules named GLOBAL- are
buildwarden's
[`global.md`](https://github.com/buildwarden/buildwarden/blob/program/componentization/docs/development/global.md).

A MUST is a hard requirement; a MUST-review also needs a person's sign-off,
because no check can judge it whole; a SHOULD is a strong recommendation.

## RELAY-01: one writer of the ledger (MUST)

Every ledger record is written by one task, which owns the ledger and its key:
the writer in `crates/relay/src/ledger/writer.rs`. Everything else asks it, over
its queue, and the records are in the order it was asked. A request that opens a
channel waits for the record's signature, which is the channel's ID.

**Check.** The compiler: the writer owns the one `Ledger`, and nothing else is
given it. Its tests hold the order and what follows a failed write. Review judges
a new place that asks for a record.

## RELAY-02: what the build receives is what the ledger records (MUST)

Every byte the relay sends to the build matches what it records. Where the relay
alters anything, headers included, it records the altered form, which is what the
build consumed.

This is the ledger's completeness of inputs: it records what the build received,
and not what an upstream sent. It holds whatever is behind the relay: an upstream
it proxies, an internal endpoint, or a replay of recorded artifacts. Build systems
hash what they download, so a byte that changes on the way breaks real builds.

**Check.** A message head is one byte string, which is sent, hashed and captured
(`crates/relay/src/http.rs`). The proxy's tests (`crates/relay/src/proxy/tests.rs`)
hold what is recorded to what was sent, and that a response is closed in the
ledger before its last byte leaves. `cargo xtask parity` compares every body's
size and hashes with the Go relay's record of the same requests. Review judges a
new path that serves the build.

## RELAY-03: both keys live in memory, for one relay (MUST-review)

The Ed25519 key that signs the ledger and the key of the CA that intercepts TLS
are never written to disk or into the ledger.

- The signing key is the anchor of the ledger's validity, and the higher stake of
  the two.
- The CA's key is trusted by the inner build alone. Each relay makes a new one
  when it starts, and none is used for two builds.

**Check.** The relay has no way to write a file ([`invariants.md`](invariants.md),
"No filesystem"), and the signing key is zeroized when the ledger is dropped.
Review judges any new handling of a key.

## RELAY-04: a change says which published shapes it touches (MUST)

A release publishes the relay in several shapes, and a driver picks one. A change
states which of them it touches:

- the binary `relay`, for a Linux host that starts it, in container mode or in vm
  mode;
- the image, `oci-image/v1`, which holds the binary alone;
- the appliance, `linux-vm/v1`, a kernel and an initramfs whose one service is the
  relay in vm mode;
- the appliance's Hyper-V variant, `hyperv-vm/v1`, a disk that boots the same.

[`running.md`](running.md) says how each is launched. A change to which upstream
addresses a build may reach is critical in all of them.

**Check.** Each shape has a specification with a suite, which a release must pass
([`conformance/README.md`](../conformance/README.md)). Review judges what a change
says of itself.

## RELAY-06: speed on the build's path (SHOULD)

A change to what every byte passes through is measured with `cargo xtask bench`
([`bench/README.md`](../bench/README.md)), before and after, and a loss is
justified.

**Check.** Review. The benchmark needs an idle machine with KVM, and CI does not
run it.

## RELAY-07: no disk; the collector is the only way out (MUST)

The relay keeps no build state on disk. Every output (the ledger, artifacts,
payloads, the build's console) streams to the host's collector, and every input it
serves (the build context, the build script) is pulled from the collector, over
the tunnel the host opens when it claims the relay. This holds in every shape
(RELAY-04) and for every driver: it is what lets the appliance run without a data
disk, and what makes the output directory the same under every driver.

A new output or input is added to the collector's protocol, a versioned interface
(GLOBAL-08) whose specifications are `collector-inputs` and `collector-outputs`.
It is never a file on the relay's side or a channel of one driver.

**Check.** [`invariants.md`](invariants.md), "No filesystem": `clippy.toml`,
`cargo xtask lint-sources` and `deny.toml`. The two collector suites run against
the relay in `cargo xtask conformance`. Review judges a new path in or out.

## RELAY-08: the relay is configured through its claim (MUST)

What configures the relay for a build is a field of the claim, as the
`relay-claim` specification has it: its upstream resolvers, the build link, the
collector, capture, upstream TLS, and all else. This holds in every shape and for
every claimant.

Only what the relay needs before it can take a claim reaches it another way, at
its launch: its own address, prefix and gateway, the address it accepts the claim
on, and the claim's token. The binary and the image take them as arguments and in
`WARDEN_CLAIM_TOKEN`; the appliance on the kernel's command line, and its Hyper-V
variant on a relay seed.

- A new setting is a new field of the claim, added to that specification first. It
  is never a new argument, environment variable, boot key or seed entry.
- A setting travels one way. It is not given both at the launch and in the claim,
  and a launch value never stands in for a field the claim leaves out. What the
  relay does without an optional field is a default that the specification or
  [`running.md`](running.md) names (GLOBAL-09, GLOBAL-10).
- What is the same for every build of a driver and says how the relay runs
  (`--mode`, `--build-if`) is how it is started, and no setting of a build.

BOOT-06, in buildwarden's
[`bootstrap.md`](https://github.com/buildwarden/buildwarden/blob/program/componentization/docs/development/bootstrap.md),
is the other half: no image or boot asset carries the launch values, which come
for each build.

**Check.** An argument, boot key or seed entry the relay does not know is refused,
which its tests hold; the `relay-claim` suite runs against it. Review judges a
setting that a change delivers outside the claim: the fix is to move it into the
claim, or, where that needs a field the specification does not have, to ask.
