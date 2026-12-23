# The throughput of the relay's forms

One workload, timed through each form of the relay, for an idea of what each
form costs. No number passes or fails anything; a transfer that errs does,
and so does a ledger that does not hold every byte of one. CI does not run
it.

```sh
cargo xtask bench build
sudo env "PATH=$PATH" target/debug/xtask bench run
```

`build`, as yourself, builds every form (the static relay, the Go relay of
`pins.toml`'s `[parity]` commit, the appliance and the unikernel), vets, tests
and builds the driver, and writes the commits it built from to
`target/bench/versions`. `run`, as root, on Linux on x86_64, has no cargo,
rustup or Go build in it. It needs `/dev/kvm`, `qemu-system-x86_64` and an
otherwise idle machine; without `/dev/kvm` it is an error, never an emulated
number. The table goes to stdout and to `target/bench/throughput-<time>.md`.

## What is timed

The conformance harness starts each form from its target file and is its
collector, its origin and its build environment. The claim's capture mode is
`none`: bodies are hashed into the ledger and not stored.

| Case | What |
|---|---|
| HTTP | one connection, one 256 MiB body |
| HTTPS | the same, intercepted |
| HTTPS x 8 | eight connections at once, 32 MiB each |
| Small | 1,000 HTTPS requests of 1 KiB, one after another on one connection |

Each runs once to warm up and then five times, from the first connection's
start (its TLS handshake included) to the last body's last byte. A cell is the
median, with the lowest and the highest: MiB/s, or requests a second for
Small. After each run, untimed, the ledger must verify and hold exactly the
bytes sent; at the end the build completes, and the whole ledger verifies.

## What may be compared

Rows are grouped by the network stack on the build's side, which costs as much
as the relay may: Linux's for a form whose build link is a kernel interface,
the harness's in-process one for a frame link. Compare within a group. The
unikernel is in both, and so relates them.

A VM has one CPU, a process all of the host's: the table says which. The
harness, its origin and its TLS run on the same machine as the form, and
share its CPUs.
