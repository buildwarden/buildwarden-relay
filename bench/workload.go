package main

import (
	"bufio"
	"context"
	"crypto/tls"
	"crypto/x509"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"strconv"
	"strings"
	"time"

	"github.com/buildwarden/buildwarden-specs/conformance/attach"
	"github.com/buildwarden/buildwarden-specs/conformance/buildenv"
	"github.com/buildwarden/buildwarden-specs/conformance/claimant"
	"github.com/buildwarden/buildwarden-specs/conformance/collector"
	"github.com/buildwarden/buildwarden-specs/conformance/ledger"
	"github.com/buildwarden/buildwarden-specs/conformance/runner"
	"github.com/buildwarden/buildwarden-specs/conformance/upstream"
)

const mib = 1 << 20

// load is one case of the workload: conns connections at once, each sending
// requests requests, one after another, for a body of size bytes.
type load struct {
	name                  string
	https                 bool
	conns, requests, size int
	// rate says that the case is told in requests per second, not in MiB
	// per second.
	rate bool
}

var cases = []load{
	{name: "HTTP", conns: 1, requests: 1, size: 256 * mib},
	{name: "HTTPS", https: true, conns: 1, requests: 1, size: 256 * mib},
	{name: "HTTPS x 8", https: true, conns: 8, requests: 1, size: 32 * mib},
	{name: "Small", https: true, conns: 1, requests: 1000, size: 1024, rate: true},
}

// bytes is what one run of the case brings into the build.
func (l load) bytes() int64 {
	return int64(l.conns) * int64(l.requests) * int64(l.size)
}

// value is the case's figure for a run that took d.
func (l load) value(d time.Duration) float64 {
	if l.rate {
		return float64(l.conns*l.requests) / d.Seconds()
	}
	return float64(l.bytes()) / mib / d.Seconds()
}

// runs is how often a case is timed, after one run that is not.
const runs = 5

// result is a case's figures, one for each timed run.
type result []float64

var (
	resolverAddr = netip.MustParseAddr("192.0.2.53")
	originAddr   = netip.MustParseAddr("192.0.2.80")
	// guestMAC is the build environment's MAC address on a frame link.
	guestMAC = net.HardwareAddr{0x02, 0, 0, 0, 0x0c, 0x03}
)

const (
	originName = "origin.example"
	// within bounds what is not timed: a completion, a ledger's catching up.
	within = 30 * time.Second
	// transferLimit bounds one run of a case.
	transferLimit = 5 * time.Minute
)

// piece is what the origin's bodies are made of. The origin writes it over
// and over, so that making a body costs a run nothing.
var piece = func() []byte {
	b := make([]byte, mib)
	for i := range b {
		b[i] = byte(i % 251)
	}
	return b
}()

// origin answers /<anything>/<n> with n bytes.
func origin(w http.ResponseWriter, r *http.Request) {
	n, err := strconv.Atoi(r.URL.Path[strings.LastIndex(r.URL.Path, "/")+1:])
	if err != nil {
		http.Error(w, "no size in the path", http.StatusBadRequest)
		return
	}
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Content-Length", strconv.Itoa(n))
	for n > 0 {
		m, err := w.Write(piece[:min(n, len(piece))])
		if err != nil {
			return
		}
		n -= m
	}
}

// build is the build environment's side of the workload.
type build struct {
	env   *buildenv.Env
	relay netip.Addr
	roots *x509.CertPool
}

// fetch opens one connection to the relay's port and sends l's requests on
// it, one after another, for path. Each body must be whole.
func (b *build) fetch(ctx context.Context, l load, path string) error {
	port := uint16(80)
	if l.https {
		port = 443
	}
	c, err := b.env.Network().Dial(ctx, "tcp", netip.AddrPortFrom(b.relay, port).String())
	if err != nil {
		return err
	}
	defer c.Close()
	if deadline, ok := ctx.Deadline(); ok {
		_ = c.SetDeadline(deadline)
	}
	if l.https {
		tc := tls.Client(c, &tls.Config{RootCAs: b.roots, ServerName: originName, MinVersion: tls.VersionTLS12})
		if err := tc.HandshakeContext(ctx); err != nil {
			return err
		}
		c = tc
	}
	req := "GET " + path + " HTTP/1.1\r\nHost: " + originName + "\r\n\r\n"
	br := bufio.NewReaderSize(c, 64<<10)
	for range l.requests {
		if _, err := io.WriteString(c, req); err != nil {
			return err
		}
		resp, err := http.ReadResponse(br, nil)
		if err != nil {
			return err
		}
		n, err := io.Copy(io.Discard, resp.Body)
		_ = resp.Body.Close()
		switch {
		case err != nil:
			return err
		case resp.StatusCode != http.StatusOK || n != int64(l.size):
			return fmt.Errorf("answered %d with %d bytes, want 200 with %d", resp.StatusCode, n, l.size)
		}
	}
	return nil
}

// once runs l's connections at once, for path, and returns how long they
// took: from the first connection's start to the last body's last byte.
func (b *build) once(ctx context.Context, l load, path string) (time.Duration, error) {
	ctx, cancel := context.WithTimeout(ctx, transferLimit)
	defer cancel()
	errs := make(chan error, l.conns)
	start := time.Now()
	for range l.conns {
		go func() { errs <- b.fetch(ctx, l, path) }()
	}
	var first error
	for range l.conns {
		if err := <-errs; err != nil && first == nil {
			first = err
		}
	}
	return time.Since(start), first
}

// recorded is how many bytes of response bodies l holds for path, by the
// payload sizes its records sign.
func recorded(l *ledger.Ledger, path string) int64 {
	at := map[int]bool{}
	var n int64
	for _, r := range l.Records {
		if r.Type == ledger.Open {
			u, _ := r.Text("url")
			at[r.Index] = strings.HasSuffix(u, path)
		}
		if at[r.Channel] && r.Schema == ledger.SchemaHTTPBody && r.PayloadSize > 0 {
			n += r.PayloadSize
		}
	}
	return n
}

// holds waits until the ledger coll was sent verifies under its key and
// holds want bytes for path: a record can follow its body's last byte.
func holds(coll *collector.Collector, key []byte, path string, want int64) error {
	deadline := time.Now().Add(within)
	for {
		data, _, _ := coll.Ledger()
		l, err := ledger.Verify(data, key)
		var got int64
		if err == nil {
			if got = recorded(l, path); got == want {
				return nil
			}
		}
		if time.Now().After(deadline) {
			if err != nil {
				return fmt.Errorf("the ledger does not verify: %w", err)
			}
			return fmt.Errorf("the ledger holds %d bytes of it, want %d", got, want)
		}
		time.Sleep(50 * time.Millisecond)
	}
}

// workload claims the relay, runs every case and completes the build.
func workload(t *runner.T) []result {
	ctx := t.Context()
	d := t.Declared()
	if d.BuildLink == nil {
		t.Fatalf("the target declares no build_link: the workload claims a vm-mode or host-mode relay")
	}
	up, err := upstream.Start(ctx, t.Network(attach.Upstream), upstream.World{
		Resolvers: []netip.Addr{resolverAddr},
		Origins:   []upstream.Origin{{Name: originName, Addr: originAddr}},
	})
	if err != nil {
		t.Fatalf("the harness's upstream: %v", err)
	}
	t.Cleanup(func() { _ = up.Close() })
	up.Origins.Handle(originName, http.HandlerFunc(origin))

	in := t.Instance(attach.Params{})
	cl := claimant.Claimant{Net: t.Network(attach.Claim), Endpoint: in.Claim()}
	coll := collector.New(collector.Form{}, nil)
	tun, rep, err := cl.Session(ctx, coll, claimant.Config{
		CaptureMode:     "none",
		UpstreamDNS:     []string{resolverAddr.String()},
		UpstreamCACerts: []string{string(up.CA.PEM())},
		BuildLink:       &claimant.BuildLink{Prefix: d.BuildLink.Prefix, Relay: d.BuildLink.Relay, Guest: d.BuildLink.Guest},
	})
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
	b := &build{relay: netip.MustParseAddr(d.BuildLink.Relay), roots: x509.NewCertPool()}
	b.roots.AddCert(ca)
	if d.Link == buildenv.Frames {
		// The instance's Stop closes the link, and the stack on it.
		link, ferr := in.Frames()
		if ferr != nil {
			t.Fatalf("the relay's frame link: %v", ferr)
		}
		b.env, err = buildenv.Start(ctx, buildenv.Config{Link: buildenv.Frames, Frames: link, MAC: guestMAC})
	} else {
		b.env, err = buildenv.Start(ctx, buildenv.Config{Link: buildenv.IP, Network: t.Network(attach.Build), Relay: b.relay})
	}
	if err != nil {
		t.Fatalf("the build environment: %v", err)
	}
	if d.Link != buildenv.Frames {
		t.Cleanup(func() { _ = b.env.Close() })
	}
	if err := b.env.Ready(ctx); err != nil {
		t.Fatalf("the relay's build side: %v", err)
	}

	results := make([]result, 0, len(cases))
	for i, l := range cases {
		var res result
		for run := range runs + 1 {
			path := fmt.Sprintf("/case-%d/run-%d/%d", i, run, l.size)
			took, err := b.once(ctx, l, path)
			if err != nil {
				t.Fatalf("%s, run %d: %v", l.name, run, err)
			}
			if err := holds(coll, key, path, l.bytes()); err != nil {
				t.Fatalf("%s, run %d: %v", l.name, run, err)
			}
			if run > 0 {
				res = append(res, l.value(took))
			}
		}
		results = append(results, res)
	}
	b.complete(t, coll, key)
	return results
}

// complete ends the build and verifies the whole ledger.
func (b *build) complete(t *runner.T, coll *collector.Collector, key []byte) {
	ctx, cancel := context.WithTimeout(t.Context(), within)
	defer cancel()
	c, err := b.env.Network().Dial(ctx, "tcp", netip.AddrPortFrom(b.relay, 80).String())
	if err != nil {
		t.Fatalf("/exit: %v", err)
	}
	defer c.Close()
	_ = c.SetDeadline(time.Now().Add(within))
	if _, err := io.WriteString(c, "POST /exit?code=0 HTTP/1.1\r\nHost: artifacts\r\nConnection: close\r\n\r\n"); err != nil {
		t.Fatalf("/exit: %v", err)
	}
	resp, err := http.ReadResponse(bufio.NewReader(c), nil)
	if err != nil {
		t.Fatalf("/exit: %v", err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("/exit: answered %d, want 200", resp.StatusCode)
	}
	data, _, ended := coll.Ledger()
	if !ended {
		t.Fatalf("the ledger's stream had not ended when /exit was answered")
	}
	l, err := ledger.Verify(data, key)
	if err != nil {
		t.Fatalf("the ledger does not verify: %v", err)
	}
	if l.Truncated != 0 || len(l.Unclosed) != 0 {
		t.Fatalf("the ledger ends %d bytes into a record, with %d channels open", l.Truncated, len(l.Unclosed))
	}
}
