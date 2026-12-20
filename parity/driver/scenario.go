package main

import (
	"bufio"
	"bytes"
	"compress/gzip"
	"context"
	"crypto/tls"
	"crypto/x509"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"strings"
	"sync"
	"time"

	"github.com/buildwarden/buildwarden-specs/conformance/attach"
	"github.com/buildwarden/buildwarden-specs/conformance/buildenv"
	"github.com/buildwarden/buildwarden-specs/conformance/claimant"
	"github.com/buildwarden/buildwarden-specs/conformance/collector"
	"github.com/buildwarden/buildwarden-specs/conformance/ledger"
	"github.com/buildwarden/buildwarden-specs/conformance/runner"
	"github.com/buildwarden/buildwarden-specs/conformance/upstream"
)

// The scenario's upstream world: one resolver, the origin the claim's
// roots verify, one whose CA they do not hold, and a name at an address
// nothing listens on.
var (
	resolverAddr    = netip.MustParseAddr("192.0.2.53")
	originAddr      = netip.MustParseAddr("192.0.2.80")
	untrustedAddr   = netip.MustParseAddr("192.0.2.81")
	unreachableAddr = netip.MustParseAddr("192.0.2.99")
)

const (
	originName      = "origin.example"
	untrustedName   = "untrusted.example"
	unreachableName = "unreachable.example"
	// within bounds each exchange.
	within = 30 * time.Second
)

// The collector's inputs, the environment and the artifacts.
var (
	script      = []byte("#!/bin/sh\nmake\n")
	bootstrap   = []byte(`{"version":1}`)
	contextFile = []byte("in the context\n")
	envPayload  = []byte(`{"type":"parity/v1","image":"example"}`)
	// envMetadata is the CBOR map {"k": 1}.
	envMetadata = []byte{0xa1, 0x61, 'k', 0x01}
	named       = bytes.Repeat([]byte("named artifact\n"), 1000)
	unnamed     = []byte("an unnamed artifact\n")
)

// outcome is what one relay recorded.
type outcome struct {
	ledger     *ledger.Ledger
	completion collector.Completion
	// captures are the captures the collector stored, artifacts its
	// artifacts by name, and environment the environment payload.
	captures    []collector.Capture
	artifacts   map[string][]byte
	environment []byte
}

// pattern is n bytes of a repeating pattern.
func pattern(n int) []byte {
	b := make([]byte, n)
	for i := range b {
		b[i] = byte('a' + i%26)
	}
	return b
}

// origin answers the scenario's paths; any other path gets the
// harness's default body.
func origin(fallback func(string) []byte) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/big":
			w.Header().Set("Content-Type", "application/octet-stream")
			_, _ = w.Write(pattern(5 << 20))
		case "/chunked":
			w.Header().Set("Content-Type", "text/plain")
			f, _ := w.(http.Flusher)
			for i := range 3 {
				fmt.Fprintf(w, "piece %d\n", i)
				if f != nil {
					f.Flush()
				}
			}
		case "/gzip":
			var b bytes.Buffer
			z := gzip.NewWriter(&b)
			_, _ = z.Write(pattern(10000))
			_ = z.Close()
			w.Header().Set("Content-Encoding", "gzip")
			w.Header().Set("Content-Type", "text/plain")
			_, _ = w.Write(b.Bytes())
		case "/headers":
			w.Header().Set("X-Parity", "response")
			w.Header().Set("Set-Cookie", "s=1")
			_, _ = w.Write([]byte("headers\n"))
		case "/post", "/put":
			body, _ := io.ReadAll(r.Body)
			w.Header().Set("Content-Type", "text/plain")
			fmt.Fprintf(w, "%s %d bytes\n", r.Method, len(body))
		case "/204":
			w.WriteHeader(http.StatusNoContent)
		case "/304":
			w.WriteHeader(http.StatusNotModified)
		default:
			b := fallback(r.URL.Path)
			w.Header().Set("Content-Type", "application/octet-stream")
			w.Header().Set("Content-Length", fmt.Sprint(len(b)))
			if r.Method != http.MethodHead {
				_, _ = w.Write(b)
			}
		}
	})
}

// build is the build environment's side of the scenario.
type build struct {
	env   *buildenv.Env
	relay netip.Addr
	roots *x509.CertPool
	ctx   context.Context

	mu       sync.Mutex
	problems []string
}

func (b *build) fail(format string, args ...any) {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.problems = append(b.problems, fmt.Sprintf(format, args...))
}

// dial opens a connection to the relay's port, over TLS for sni when it is
// not empty, trusting the claim's CA.
func (b *build) dial(port uint16, sni string) (net.Conn, error) {
	ctx, cancel := context.WithTimeout(b.ctx, within)
	defer cancel()
	c, err := b.env.Network().Dial(ctx, "tcp", netip.AddrPortFrom(b.relay, port).String())
	if err != nil {
		return nil, err
	}
	_ = c.SetDeadline(time.Now().Add(within))
	if sni == "" {
		return c, nil
	}
	tc := tls.Client(c, &tls.Config{RootCAs: b.roots, ServerName: sni, MinVersion: tls.VersionTLS12})
	if err := tc.HandshakeContext(ctx); err != nil {
		_ = c.Close()
		return nil, err
	}
	return tc, nil
}

// exchange sends each of reqs on one connection and reads each response;
// it fails the scenario unless their statuses are want.
func (b *build) exchange(port uint16, sni string, want []int, reqs ...string) {
	what := strings.SplitN(reqs[0], "\r\n", 2)[0]
	c, err := b.dial(port, sni)
	if err != nil {
		b.fail("%s: %v", what, err)
		return
	}
	defer c.Close()
	br := bufio.NewReader(c)
	for i, req := range reqs {
		if _, err := io.WriteString(c, req); err != nil {
			b.fail("%s: %v", what, err)
			return
		}
		method, _, _ := strings.Cut(req, " ")
		resp, err := http.ReadResponse(br, &http.Request{Method: method})
		if err != nil {
			b.fail("%s: %v", what, err)
			return
		}
		_, err = io.Copy(io.Discard, resp.Body)
		_ = resp.Body.Close()
		if err != nil {
			b.fail("%s: reading the body: %v", what, err)
		}
		if resp.StatusCode != want[i] {
			b.fail("%s: answered %d, want %d", strings.SplitN(req, "\r\n", 2)[0], resp.StatusCode, want[i])
		}
	}
}

// request is an HTTP/1.1 request for host, with fields, and the body with
// its length when there is one; it closes the connection unless keep.
func request(method, target, host string, body []byte, keep bool, fields ...string) string {
	var s strings.Builder
	fmt.Fprintf(&s, "%s %s HTTP/1.1\r\nHost: %s\r\n", method, target, host)
	if !keep {
		s.WriteString("Connection: close\r\n")
	}
	for _, f := range fields {
		s.WriteString(f + "\r\n")
	}
	if body != nil {
		fmt.Fprintf(&s, "Content-Length: %d\r\n", len(body))
	}
	s.WriteString("\r\n")
	s.Write(body)
	return s.String()
}

// guestMAC is the build environment's MAC address on a frame link.
var guestMAC = net.HardwareAddr{0x02, 0, 0, 0, 0x0c, 0x03}

// scenario claims the relay, runs the exchanges and completes the build,
// leaving what the relay recorded in out.
func scenario(t *runner.T, out *outcome) {
	ctx := t.Context()
	d := t.Declared()
	if d.BuildLink == nil {
		t.Fatalf("the target declares no build_link: the scenario claims a vm-mode or host-mode relay")
	}
	up, err := upstream.Start(ctx, t.Network(attach.Upstream), upstream.World{
		Resolvers: []netip.Addr{resolverAddr},
		Origins:   []upstream.Origin{{Name: originName, Addr: originAddr}},
	})
	if err != nil {
		t.Fatalf("the harness's upstream: %v", err)
	}
	t.Cleanup(func() { _ = up.Close() })
	up.Origins.Handle(originName, origin(func(path string) []byte { return upstream.Body(originName, path) }))
	other, err := upstream.NewCA()
	if err != nil {
		t.Fatalf("a CA the claim does not hold: %v", err)
	}
	untrusted, err := upstream.StartOrigins(ctx, t.Network(attach.Upstream), other, []upstream.Origin{{Name: untrustedName, Addr: untrustedAddr}})
	if err != nil {
		t.Fatalf("the untrusted origin: %v", err)
	}
	t.Cleanup(func() { _ = untrusted.Close() })
	for _, r := range up.Resolvers {
		r.Set(untrustedName, untrustedAddr)
		r.Set(unreachableName, unreachableAddr)
	}

	in := t.Instance(attach.Params{})
	cl := claimant.Claimant{Net: t.Network(attach.Claim), Endpoint: in.Claim()}
	coll := collector.New(collector.Form{
		Script: script, Bootstrap: bootstrap,
		Context: map[string][]byte{"file.txt": contextFile, "dir/inner.txt": contextFile},
	}, nil)
	cfg := claimant.Config{
		CaptureMode:     "all",
		UpstreamDNS:     []string{resolverAddr.String()},
		UpstreamCACerts: []string{string(up.CA.PEM())},
		Environment:     &claimant.Environment{Type: "parity/v1", Payload: envPayload, Metadata: envMetadata},
		BuildLink:       &claimant.BuildLink{Prefix: d.BuildLink.Prefix, Relay: d.BuildLink.Relay, Guest: d.BuildLink.Guest},
	}
	tun, rep, err := cl.Session(ctx, coll, cfg)
	if tun != nil {
		t.Cleanup(func() { _ = tun.Close() })
	}
	if err != nil {
		t.Fatalf("the tunnel and the claim: %v", err)
	}
	_, ca, key, err := rep.Identity()
	if err != nil {
		t.Fatalf("the claim: %v", err)
	}
	relay := netip.MustParseAddr(d.BuildLink.Relay)
	var env *buildenv.Env
	if d.Link == buildenv.Frames {
		// Host mode: the build environment's stack on the harness's end of
		// the frame link, which the instance's Stop closes, and its stack
		// with it.
		link, ferr := in.Frames()
		if ferr != nil {
			t.Fatalf("the relay's frame link: %v", ferr)
		}
		env, err = buildenv.Start(ctx, buildenv.Config{Link: buildenv.Frames, Frames: link, MAC: guestMAC})
	} else {
		env, err = buildenv.Start(ctx, buildenv.Config{Link: buildenv.IP, Network: t.Network(attach.Build), Relay: relay})
	}
	if err != nil {
		t.Fatalf("the build environment: %v", err)
	}
	if d.Link != buildenv.Frames {
		t.Cleanup(func() { _ = env.Close() })
	}
	if err := env.Ready(ctx); err != nil {
		t.Fatalf("the relay's build side: %v", err)
	}
	roots := x509.NewCertPool()
	roots.AddCert(ca)
	b := &build{env: env, relay: relay, roots: roots, ctx: ctx}

	// 1 to 7, at once.
	var wg sync.WaitGroup
	for _, f := range []func(){
		func() { b.exchange(80, "", []int{200}, request("GET", "/small", originName, nil, false)) },
		func() { b.exchange(80, "", []int{200}, request("GET", "/big", originName, nil, false)) },
		func() { b.exchange(80, "", []int{200}, request("GET", "/chunked", originName, nil, false)) },
		func() {
			b.exchange(80, "", []int{200}, request("GET", "/gzip", originName, nil, false, "Accept-Encoding: gzip"))
		},
		func() {
			b.exchange(443, originName, []int{200}, request("GET", "/headers", originName, nil, false,
				"X-Parity: request", "Authorization: Bearer secret", "Cookie: a=b"))
		},
		func() { b.exchange(80, "", []int{200}, request("POST", "/post", originName, pattern(3000), false)) },
		func() {
			b.exchange(443, originName, []int{200}, request("PUT", "/put", originName, pattern(4000), false))
		},
		func() {
			b.exchange(80, "", []int{200, 204, 304}, request("HEAD", "/small", originName, nil, true),
				request("GET", "/204", originName, nil, true), request("GET", "/304", originName, nil, false))
		},
		func() {
			b.exchange(80, "", []int{200}, "GET /ten HTTP/1.0\r\nHost: "+originName+"\r\n\r\n")
		},
		func() {
			b.exchange(80, "", []int{200, 200}, request("GET", "/keep1", originName, nil, true),
				request("GET", "/keep2", originName, nil, false))
		},
	} {
		wg.Go(f)
	}
	wg.Wait()
	// 8: an unreachable upstream and an unverifiable one.
	b.exchange(80, "", []int{502}, request("GET", "/", unreachableName, nil, false))
	b.exchange(443, untrustedName, []int{502}, request("GET", "/", untrustedName, nil, false))
	// 9 to 11: the inputs, the context and the artifacts.
	b.exchange(80, "", []int{200}, request("GET", "/build-script", "artifacts", nil, false))
	b.exchange(80, "", []int{200}, request("GET", "/bootstrap", "artifacts", nil, false))
	b.exchange(80, "", []int{200}, request("GET", "/file.txt", "cwd", nil, false))
	b.exchange(80, "", []int{200}, request("GET", "/dir/", "cwd", nil, false))
	b.exchange(80, "", []int{404}, request("GET", "/missing.txt", "cwd", nil, false))
	b.exchange(80, "", []int{200}, request("POST", "/named.bin", "artifacts", named, false))
	b.exchange(80, "", []int{200}, request("POST", "/", "artifacts", unnamed, false))
	for _, p := range b.problems {
		t.Errorf("%s", p)
	}
	// 12: the completion.
	b.problems = nil
	b.exchange(80, "", []int{200}, request("POST", "/exit?code=0", "artifacts", nil, false))
	for _, p := range b.problems {
		t.Fatalf("%s", p)
	}
	deadline := time.Now().Add(within)
	for {
		c, ok := coll.Completion()
		if ok {
			out.completion = c
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("no completion within %s of /exit", within)
		}
		time.Sleep(20 * time.Millisecond)
	}
	data, _, ended := coll.Ledger()
	if !ended {
		t.Fatalf("the ledger's stream had not ended at the completion")
	}
	l, err := ledger.Verify(data, key)
	if err != nil {
		t.Fatalf("the ledger does not verify: %v", err)
	}
	out.ledger = l
	out.captures = coll.Captures()
	out.artifacts = coll.Artifacts()
	out.environment, _ = coll.Environment()
}
