module github.com/buildwarden/buildwarden-relay/conformance/relay-release-forms

go 1.26.3

tool github.com/buildwarden/buildwarden-specs/relay-release-forms/cmd/bw-conformance-relay-release-forms

require (
	github.com/BurntSushi/toml v1.6.0 // indirect
	github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.3 // indirect
	github.com/buildwarden/buildwarden-specs/relay-release-forms v0.1.0-dev.1.0.20261221220154-a97e5c2c083e // indirect
	github.com/miekg/dns v1.1.73 // indirect
	github.com/santhosh-tekuri/jsonschema/v6 v6.0.2 // indirect
	golang.org/x/net v0.57.0 // indirect
	golang.org/x/sys v0.47.0 // indirect
	golang.org/x/text v0.40.0 // indirect
)

replace github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.3 => github.com/buildwarden/buildwarden-specs/conformance v0.3.0-dev.2.0.20261221220154-a97e5c2c083e
