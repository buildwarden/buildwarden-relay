# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability in the BuildWarden relay, please
report it responsibly.

**Do not open a public GitHub issue for security vulnerabilities.**

Instead, please email: **jeff@edwardsj.com** (Jeff Edwards, maintainer)

Include:
- Description of the vulnerability
- Steps to reproduce
- Impact assessment (what an attacker could achieve)
- Any suggested fix (optional)

## Response Timeline

- **Acknowledgment**: within 7 days
- **Initial assessment**: within 7 days
- **Fix or mitigation**: targeting 30 days for critical issues

## Scope

This repository is the Rust relay: `relay-core` holds its behaviour,
and `relay-native` serves it on Linux. A vulnerability in the Go relay, which
BuildWarden runs until the Rust relay replaces it, belongs to
[buildwarden/buildwarden](https://github.com/buildwarden/buildwarden/blob/main/SECURITY.md),
reported the same way.

The following are in scope:

- Anything that lets relay code break one of its invariants
  ([`docs/invariants.md`](docs/invariants.md)) without a check failing: use of
  `unsafe`, the filesystem or a spawned process, or a dependency outside what
  `deny.toml` admits
- Weaknesses in this repository's build and CI that would let a pull request
  change what a trunk builds or caches, or read a credential
- Weaknesses in the release workflow that would let a release be published
  without a maintainer's tag, or with files other than those it built and tested
- Once the relay has behaviour: signature forgery or chain bypass in the
  ledger it writes, traffic that bypasses it, key material leaving its memory,
  and crafted input that crashes it or runs code in it

The following are out of scope:

- Denial of service against the relay (it is ephemeral and single-tenant)
- Issues requiring physical access to the build host
- Vulnerabilities in upstream dependencies (report those upstream)
