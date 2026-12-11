package main

import (
	"encoding/hex"
	"fmt"
	"slices"
	"strings"

	"github.com/buildwarden/buildwarden-specs/conformance/ledger"
)

// What the comparison holds the two relays to, and what it leaves out.
//
// Compared: the header's version, scheme, hashes, and schemas by $id; the
// multiset of channels, keyed by kind and http-open's method, url and
// protocol, or by artifact name; per channel, which parts exist and that it
// is closed; each direction's body, by its size and, when one record holds
// it, its hash block, all four digests; the http-body status; http-headers
// metadata as a multiset of (lower-case name, value) without Connection;
// the captured header blocks parsed into field multisets; the environment
// record's payload digest and metadata; and the completion's exit code.
//
// Not compared: keys, signatures, the CA and its leaves (random, and of
// algorithms that differ on purpose); times (the Date field among them) and
// heartbeats; record order across channels and chain positions
// (concurrency); the number and size of checkpoints (chunking); CBOR bytes
// (values are compared); raw header-block bytes and the relay's own 502's
// fields (Go re-serialises them: N20, O10); capture names (N15); DNS, DHCP,
// /ca.pem, /ca.crl and listings, which neither relay records; the TLS group;
// the header's environment null (H1); and each divergence the design lists,
// which a Rust test proves instead.

// summary is what is compared of one relay's run.
type summary struct {
	header      []string
	channels    []string
	environment string
	blocks      []string
	exit        int64
}

// short is a schema's name without its $id's prefix and suffix.
func short(id string) string {
	id = strings.TrimSuffix(id, ".json")
	if i := strings.LastIndex(id, "/"); i >= 0 {
		return id[i+1:]
	}
	return id
}

func direction(r ledger.Record) string {
	switch {
	case r.PayloadSize > 0:
		return "in"
	case r.PayloadSize < 0:
		return "out"
	}
	return "none"
}

// headerFields are the http-headers metadata's (name, value) pairs, the
// name in lower case, without Connection and Date, sorted.
func headerFields(r ledger.Record) []string {
	list, _ := r.Metadata["headers"].([]any)
	var out []string
	for _, x := range list {
		pair, _ := x.([]any)
		if len(pair) != 2 {
			out = append(out, fmt.Sprintf("malformed %v", x))
			continue
		}
		name := strings.ToLower(fmt.Sprint(pair[0]))
		if name == "connection" || name == "date" {
			continue
		}
		out = append(out, fmt.Sprintf("%s=%v", name, pair[1]))
	}
	slices.Sort(out)
	return out
}

// describe is one channel as compared: its key, its parts, whether it is
// closed, its bodies, statuses and header metadata.
func describe(open ledger.Record, recs []ledger.Record, closed bool) string {
	key := short(open.Schema)
	if m, ok := open.Text("method"); ok {
		u, _ := open.Text("url")
		p, _ := open.Text("protocol")
		key = fmt.Sprintf("exchange %s %s %s", m, u, p)
	}
	parts := map[string]bool{}
	sizes := map[string]int64{}
	digests := map[string][]string{}
	var statuses, headers []string
	for _, r := range append([]ledger.Record{open}, recs...) {
		dir := direction(r)
		parts[fmt.Sprintf("%s %s %s", r.Type, short(r.Schema), dir)] = true
		if name, ok := r.Text("name"); ok && short(r.Schema) == "artifact" {
			key = "artifact " + name
		}
		switch short(r.Schema) {
		case "http-headers":
			headers = append(headers, dir+" "+strings.Join(headerFields(r), " "))
			continue
		case "http-body":
			if s, ok := r.Int("status"); ok {
				statuses = append(statuses, fmt.Sprint(s))
			}
		case "artifact", "environment", "environment-container":
			if r.Type != ledger.Open {
				statuses = append(statuses, fmt.Sprintf("%v", r.Metadata))
			}
		}
		if r.PayloadSize != 0 {
			sizes[dir] += r.Size()
			digests[dir] = append(digests[dir], hex.EncodeToString(r.HashBlock))
		}
	}
	var b strings.Builder
	b.WriteString(key)
	names := make([]string, 0, len(parts))
	for p := range parts {
		names = append(names, p)
	}
	slices.Sort(names)
	fmt.Fprintf(&b, "\n    parts: %s", strings.Join(names, ", "))
	fmt.Fprintf(&b, "\n    closed: %v", closed)
	for _, dir := range []string{"in", "out"} {
		if sizes[dir] == 0 {
			continue
		}
		d := fmt.Sprintf("%d records", len(digests[dir]))
		if len(digests[dir]) == 1 {
			d = digests[dir][0]
		}
		fmt.Fprintf(&b, "\n    body %s: %d bytes, %s", dir, sizes[dir], d)
	}
	slices.Sort(headers)
	for _, h := range headers {
		fmt.Fprintf(&b, "\n    headers %s", h)
	}
	if len(statuses) > 0 {
		fmt.Fprintf(&b, "\n    status: %s", strings.Join(statuses, ", "))
	}
	return b.String()
}

// block is a captured header block as a field multiset: its first line,
// then its fields without Connection and Date, sorted. A response's first
// line is its status alone, since Go re-serialises the version (O10); the
// relay's own 502 is left out ("" here), since Go re-serialises it (N20).
func block(body []byte) string {
	lines := strings.Split(strings.TrimRight(string(body), "\r\n"), "\r\n")
	if version, status, ok := strings.Cut(lines[0], " "); ok && strings.HasPrefix(version, "HTTP/") {
		code, _, _ := strings.Cut(status, " ")
		if code == "502" {
			return ""
		}
		lines[0] = "status " + code
	}
	var fields []string
	for _, l := range lines[1:] {
		name, value, _ := strings.Cut(l, ":")
		name = strings.ToLower(strings.TrimSpace(name))
		if name == "connection" || name == "date" {
			continue
		}
		fields = append(fields, name+"="+strings.TrimSpace(value))
	}
	slices.Sort(fields)
	return lines[0] + " | " + strings.Join(fields, " ")
}

func summarize(out *outcome) summary {
	l := out.ledger
	h := l.Header
	s := summary{
		header: []string{
			fmt.Sprintf("version %d", h.Version),
			"scheme " + h.Scheme,
			"hashes " + strings.Join(h.Hashes, ", "),
			"schemas " + strings.Join(h.Schemas, ", "),
		},
		exit: out.completion.ExitCode,
	}
	unclosed := map[int]bool{}
	for _, i := range l.Unclosed {
		unclosed[i] = true
	}
	opens := map[int]ledger.Record{}
	recs := map[int][]ledger.Record{}
	var order []int
	for _, r := range l.Records {
		if r.Type == ledger.Open {
			opens[r.Index] = r
			order = append(order, r.Index)
			continue
		}
		recs[r.Channel] = append(recs[r.Channel], r)
	}
	env, hasEnv := l.Environment()
	for _, i := range order {
		if hasEnv && env.Channel == i {
			s.environment = fmt.Sprintf("payload %s, metadata %v", hex.EncodeToString(env.HashBlock), env.Metadata)
			continue
		}
		s.channels = append(s.channels, describe(opens[i], recs[i], !unclosed[i]))
	}
	slices.Sort(s.channels)
	for _, c := range out.captures {
		if strings.HasSuffix(c.Sent, "request-headers") || strings.HasSuffix(c.Sent, "response-headers") {
			if b := block(c.Body); b != "" {
				s.blocks = append(s.blocks, b)
			}
		}
	}
	slices.Sort(s.blocks)
	return s
}

// multiset is what one sorted list has that the other has not, each in
// one line per entry.
func multiset(what string, golist, rust []string) []string {
	var problems []string
	count := map[string]int{}
	for _, x := range golist {
		count[x]++
	}
	for _, x := range rust {
		count[x]--
	}
	keys := make([]string, 0, len(count))
	for k := range count {
		keys = append(keys, k)
	}
	slices.Sort(keys)
	for _, k := range keys {
		switch n := count[k]; {
		case n > 0:
			problems = append(problems, fmt.Sprintf("%s only the Go relay has (%d):\n    %s", what, n, k))
		case n < 0:
			problems = append(problems, fmt.Sprintf("%s only the Rust relay has (%d):\n    %s", what, -n, k))
		}
	}
	return problems
}

// compare is every difference between the two summaries.
func compare(golang, rust summary) []string {
	problems := multiset("a header value", golang.header, rust.header)
	problems = append(problems, multiset("a channel", golang.channels, rust.channels)...)
	problems = append(problems, multiset("a captured header block", golang.blocks, rust.blocks)...)
	if golang.environment != rust.environment {
		problems = append(problems, fmt.Sprintf("the environment record: Go %s, Rust %s", golang.environment, rust.environment))
	}
	if golang.exit != rust.exit {
		problems = append(problems, fmt.Sprintf("the completion's exit code: Go %d, Rust %d", golang.exit, rust.exit))
	}
	return problems
}
