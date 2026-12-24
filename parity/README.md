# Parity with the Go relay

A differential run of one scenario against buildwarden's Go relay and this
relay, both started by the conformance harness, in vm mode and again in
host mode. It holds every record's metadata to the schema its ledger header
names, and the two ledgers to each other on what is material to what a build produced.

| Path | What |
|---|---|
| `gorelay/` | A Go module that requires `github.com/buildwarden/buildwarden` at the pseudo-version of the commit `pins.toml` names under `[parity]`. The Go relay is built from it (`cmd/relay`, `CGO_ENABLED=0`), and its `specs/` holds the metadata schemas. |
| `driver/` | The driver, `parity`: a Go module that requires the conformance harness at the version the pins of the five suites that run against a relay, in `conformance/`, require. `compare.go` lists what is compared and what is not, and why. |
| `targets/` | The two relays as the harness launches them, a pair per mode: `go-vm.toml` and `rust-vm.toml`; `go-host.toml` and `rust-host.toml`, each on a frames link handed to it as file descriptor 3. |

`cargo xtask check-pins` holds `gorelay/go.mod`'s pseudo-version to the full
commit in `pins.toml`, and `driver/go.mod`'s harness lines to those of
the same five suites' pins. A release's two suites may each name another
harness (`conformance/README.md`). To move the Go relay, change both in one commit and run
`GOWORK=off go mod tidy` in `gorelay/`.

## Running it

```sh
cargo xtask parity build
sudo env "PATH=$PATH" target/debug/xtask parity run
```

`build`, as yourself, stages the static relay as `conformance build` does,
builds the Go relay to `target/parity/relay-go`, vets, tests and builds the
driver to `target/parity/bin/parity`, and copies the schemas to
`target/parity/specs`. `run` needs root, for the harness's network
namespaces, and has no cargo, rustup or Go build in it. CI's `parity` job runs
both on every pull request.

## The scenario

One claim with capture_mode `all`, the harness's resolver, the harness's
origin CA as the only upstream root, and an environment of type `parity/v1`.
The build then sends, the first ten at once: small, 5 MiB, chunked and gzip
GETs; an HTTPS GET with custom headers, `Authorization` and a cookie; an HTTP
POST and an HTTPS PUT; HEAD, 204 and 304 on a kept-alive connection; an
HTTP/1.0 request; two requests on one connection; an unreachable and an
unverifiable upstream; `/build-script` and `/bootstrap`; a `cwd` file, a
listing and a missing path; a named and an unnamed artifact; and `/exit` 0.

A schema failure of the Go relay is reported against it, as a defect of the
Go relay; it is fixed there, never matched here.
