package main

import (
	"context"
	"crypto/sha256"
	"crypto/tls"
	"errors"
	"flag"
	"fmt"
	"log"
	"net"
	"net/http"
	"net/netip"
	"os"
	"os/signal"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"github.com/buildwarden/buildwarden-specs/conformance/attach"
	"github.com/buildwarden/buildwarden-specs/conformance/claimant"
	"github.com/buildwarden/buildwarden-specs/conformance/collector"
	"github.com/buildwarden/buildwarden-specs/conformance/ledger"
	"github.com/buildwarden/buildwarden-specs/conformance/upstream"
	"github.com/miekg/dns"
)

// resolve starts the upstream resolver: port 53 of every address, over UDP
// and TCP, answering A for name with addr and anything else with NXDOMAIN.
//
// macOS lets an unprivileged process bind a low port on the wildcard address
// only, so the origin and the resolver are reached at whichever of the Mac's
// addresses the relay dials. The harness's resolver, on a wildcard socket,
// answers from the address the routing table picks, which a relay VM behind
// NAT then drops; dns.Server's own listener answers from the address asked.
//
// at is the resolver's address. From the Mac itself, a host-mode relay's
// upstream, the test machine's pf redirects port 53 of a documentation
// address on lo0 to port 10053 of it (and 80 and 443 to 10080 and 10443:
// release.yml, "conformance on macOS"), so the resolver listens there too.
func resolve(name string, addr, at netip.Addr, queries *atomic.Int64) error {
	h := dns.HandlerFunc(func(w dns.ResponseWriter, r *dns.Msg) {
		queries.Add(1)
		m := new(dns.Msg)
		m.SetReply(r)
		m.Authoritative = true
		if len(r.Question) != 1 || !strings.EqualFold(r.Question[0].Name, name+".") {
			m.Rcode = dns.RcodeNameError
		} else if q := r.Question[0]; q.Qtype == dns.TypeA {
			m.Answer = append(m.Answer, &dns.A{
				Hdr: dns.RR_Header{Name: q.Name, Rrtype: dns.TypeA, Class: dns.ClassINET, Ttl: 60},
				A:   addr.AsSlice(),
			})
		}
		_ = w.WriteMsg(m)
	})
	for _, listen := range []string{"0.0.0.0:53", net.JoinHostPort(at.String(), "10053")} {
		for _, network := range []string{"udp4", "tcp4"} {
			up := make(chan error, 1)
			srv := &dns.Server{Addr: listen, Net: network, Handler: h, NotifyStartedFunc: func() { up <- nil }}
			go func() { up <- srv.ListenAndServe() }()
			if err := <-up; err != nil {
				if listen == "0.0.0.0:53" {
					return err
				}
				log.Printf("upstream: no resolver on %s (%v)", listen, err)
			}
		}
	}
	return nil
}

// piece is what the origin's bodies are made of, as in bench/.
var piece = func() []byte {
	b := make([]byte, mib)
	for i := range b {
		b[i] = byte(i % 251)
	}
	return b
}()

// seen counts the origin's requests, and logs each that is not a case's.
type seen struct {
	mu sync.Mutex
	n  int
}

// origin answers /case-.../<n> with n bytes, as bench/'s does, and anything
// else with a line that says who asked for what: the probe's evidence of
// what reached the Mac.
func (s *seen) origin(scheme string) http.HandlerFunc {
	return func(w http.ResponseWriter, r *http.Request) {
		s.mu.Lock()
		s.n++
		s.mu.Unlock()
		if !strings.HasPrefix(r.URL.Path, "/case-") {
			log.Printf("origin (%s): %s %s, Host %q, from %s, to %v", scheme, r.Method, r.URL.Path, r.Host, r.RemoteAddr,
				r.Context().Value(http.LocalAddrContextKey))
			fmt.Fprintf(w, "mac-origin: %s Host=%s peer=%s\n", scheme, r.Host, r.RemoteAddr)
			return
		}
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
}

// canary is a listener of the Mac's own that is no part of the relay's
// upstream: a build that reads its line has reached the host.
func canary(port int) error {
	ln, err := net.Listen("tcp4", fmt.Sprintf("0.0.0.0:%d", port))
	if err != nil {
		return err
	}
	go func() {
		_ = http.Serve(ln, http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			log.Printf("canary: %s %s, Host %q, from %s, to %v", r.Method, r.URL.Path, r.Host, r.RemoteAddr,
				r.Context().Value(http.LocalAddrContextKey))
			fmt.Fprintf(w, "mac-canary: Host=%s peer=%s\n", r.Host, r.RemoteAddr)
		}))
	}()
	return nil
}

var (
	natLine   = regexp.MustCompile(`init: nat-if=\S+ (\d+\.\d+\.\d+\.\d+) `)
	readyLine = regexp.MustCompile(`relay .* started: mode vm, `)
)

// claimAddress reads the relay VM's claim address from its console: the
// init's nat-if line, once the relay has said that it started.
func claimAddress(ctx context.Context, console string) (string, error) {
	for {
		b, _ := os.ReadFile(console)
		if m := regexp.MustCompile(`init: stopped: .*`).Find(b); m != nil {
			return "", fmt.Errorf("the appliance's boot stopped: %s", m)
		}
		if nat := natLine.FindSubmatch(b); nat != nil && readyLine.Match(b) {
			return string(nat[1]) + ":8301", nil
		}
		select {
		case <-ctx.Done():
			return "", fmt.Errorf("no claim address on %s: %w", console, ctx.Err())
		case <-time.After(50 * time.Millisecond):
		}
	}
}

// recorded is how many bytes of response bodies l holds for path, by the
// payload sizes its records sign (bench/workload.go).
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

func host(args []string) error {
	fset := flag.NewFlagSet("host", flag.ContinueOnError)
	claim := fset.String("claim", "", "the relay's claim address, <address>:<port>")
	console := fset.String("console", "", "the relay VM's console file, to read the claim address from")
	token := fset.String("token", "", "the claim token")
	resolver := fset.String("resolver", "192.0.2.53", "the resolver's address, the claim's upstream_dns")
	originAddr := fset.String("origin", "192.0.2.80", "the address the resolver gives for "+originName)
	claimed := fset.String("claimed-file", "", "a file to write once the relay is claimed")
	bench := fset.Bool("bench", false, "wait for the build's completion and hold the ledger to the workload")
	limit := fset.Duration("limit", 30*time.Minute, "how long to serve, or to wait for the completion")
	canaryPort := fset.Int("canary", 7100, "the port of a listener that is not part of the upstream")
	if err := fset.Parse(args); err != nil {
		return err
	}
	log.SetFlags(log.Ltime | log.Lmicroseconds)
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	ctx, cancel := context.WithTimeout(ctx, *limit)
	defer cancel()

	// The upstream: bench/'s resolver and origin, on the Mac.
	ca, err := upstream.NewCA()
	if err != nil {
		return err
	}
	raddr, err := netip.ParseAddr(*resolver)
	if err != nil {
		return err
	}
	oaddr, err := netip.ParseAddr(*originAddr)
	if err != nil {
		return err
	}
	var queries atomic.Int64
	if err := resolve(originName, oaddr, raddr, &queries); err != nil {
		return fmt.Errorf("the resolver: %w", err)
	}
	leaf, err := ca.Leaf(originName)
	if err != nil {
		return err
	}
	var s seen
	plain, err := net.Listen("tcp4", "0.0.0.0:80")
	if err != nil {
		return fmt.Errorf("the origin: %w", err)
	}
	secure, err := tls.Listen("tcp4", "0.0.0.0:443", &tls.Config{Certificates: []tls.Certificate{leaf}, MinVersion: tls.VersionTLS12})
	if err != nil {
		return fmt.Errorf("the origin: %w", err)
	}
	// The pf redirect's ports, for a host-mode relay (resolve, above).
	if l, err := net.Listen("tcp4", net.JoinHostPort(oaddr.String(), "10080")); err == nil {
		go func() { _ = http.Serve(l, s.origin("http")) }()
	} else {
		log.Printf("upstream: no origin on %s:10080 (%v)", oaddr, err)
	}
	if l, err := tls.Listen("tcp4", net.JoinHostPort(oaddr.String(), "10443"), &tls.Config{Certificates: []tls.Certificate{leaf}, MinVersion: tls.VersionTLS12}); err == nil {
		go func() { _ = http.Serve(l, s.origin("https")) }()
	} else {
		log.Printf("upstream: no origin on %s:10443 (%v)", oaddr, err)
	}
	go func() { _ = http.Serve(plain, s.origin("http")) }()
	go func() { _ = http.Serve(secure, s.origin("https")) }()
	if err := canary(*canaryPort); err != nil {
		return fmt.Errorf("the canary: %w", err)
	}
	log.Printf("upstream: resolver %s:53 and origin %s (%s) :80 :443, canary :%d, all on the wildcard address", raddr, originName, oaddr, *canaryPort)

	// The claim.
	addr := *claim
	if addr == "" {
		if *console == "" {
			return errors.New("give -claim or -console")
		}
		if addr, err = claimAddress(ctx, *console); err != nil {
			return err
		}
	}
	log.Printf("claim: the relay's claim address is %s", addr)
	cl := claimant.Claimant{Net: attach.Host(netip.IPv4Unspecified()), Endpoint: attach.Endpoint{Address: addr, Token: *token}}
	coll := collector.New(collector.Form{}, nil)
	began := time.Now()
	tun, rep, err := cl.Session(ctx, coll, claimant.Config{
		CaptureMode:     "none",
		UpstreamDNS:     []string{raddr.String()},
		UpstreamCACerts: []string{string(ca.PEM())},
		BuildLink:       &claimant.BuildLink{Prefix: "10.100.0.0/30", Relay: "10.100.0.1", Guest: "10.100.0.2"},
	})
	if tun != nil {
		defer tun.Close()
	}
	if err != nil {
		return fmt.Errorf("the tunnel and the claim: %w", err)
	}
	_, cert, key, err := rep.Identity()
	if err != nil {
		return fmt.Errorf("the claim: %w", err)
	}
	log.Printf("claim: answered 200 in %s; the relay's CA is %x", time.Since(began).Round(time.Millisecond), sha256.Sum256(cert.Raw))
	if *claimed != "" {
		if err := os.WriteFile(*claimed, []byte(addr+"\n"), 0o644); err != nil {
			return err
		}
	}

	select {
	case <-coll.Done():
		log.Printf("collector: the build completed")
	case <-ctx.Done():
		log.Printf("collector: stopped with no completion (%v)", ctx.Err())
		if *bench {
			return errors.New("the build did not complete")
		}
	}
	s.mu.Lock()
	log.Printf("origin: %d requests answered", s.n)
	s.mu.Unlock()
	log.Printf("resolver: %d queries", queries.Load())

	data, _, ended := coll.Ledger()
	l, verr := ledger.Verify(data, key)
	if verr != nil {
		if *bench {
			return fmt.Errorf("the ledger does not verify: %w", verr)
		}
		log.Printf("ledger: %d bytes, does not verify: %v", len(data), verr)
		return nil
	}
	log.Printf("ledger: %d bytes, %d records, verifies under the claim's key; stream ended %v, truncated %d, unclosed %d",
		len(data), len(l.Records), ended, l.Truncated, len(l.Unclosed))
	if !*bench {
		return nil
	}
	// Every run of every case, held to its bytes. bench/ checks after each
	// run; here the build is a VM, so it is checked once, at the end.
	bad := 0
	for i, c := range cases {
		for run := range runs + 1 {
			p := path(i, run, c)
			if got := recorded(l, p); got != c.bytes() {
				bad++
				log.Printf("ledger: %s holds %d bytes, want %d", p, got, c.bytes())
			}
		}
	}
	if bad != 0 || !ended || l.Truncated != 0 || len(l.Unclosed) != 0 {
		return fmt.Errorf("the ledger does not hold the workload: %d paths wrong", bad)
	}
	log.Printf("ledger: holds exactly the bytes of all %d runs", len(cases)*(runs+1))
	return nil
}
