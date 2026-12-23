package main

import (
	"bufio"
	"context"
	"crypto/tls"
	"crypto/x509"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"net/http"
	"sort"
	"time"
)

// transferLimit bounds one run of a case.
const transferLimit = 5 * time.Minute

// fetchCA reads the relay's CA from its control plane, as a build does.
func fetchCA(relay string) (*x509.CertPool, error) {
	var last error
	for range 40 {
		c := http.Client{Timeout: 5 * time.Second}
		resp, err := c.Get("http://" + net.JoinHostPort(relay, "8300") + "/ca.pem")
		if err != nil {
			last = err
			time.Sleep(250 * time.Millisecond)
			continue
		}
		pem, err := io.ReadAll(resp.Body)
		_ = resp.Body.Close()
		if err != nil || resp.StatusCode != http.StatusOK {
			return nil, fmt.Errorf("/ca.pem: answered %d (%v)", resp.StatusCode, err)
		}
		pool := x509.NewCertPool()
		if !pool.AppendCertsFromPEM(pem) {
			return nil, errors.New("/ca.pem holds no certificate")
		}
		return pool, nil
	}
	return nil, fmt.Errorf("/ca.pem: %w", last)
}

// fetch opens one connection to the relay's port and sends l's requests on
// it, one after another, for path. Each body must be whole.
func fetch(ctx context.Context, relay string, roots *x509.CertPool, l load, path string) error {
	port := "80"
	if l.https {
		port = "443"
	}
	var d net.Dialer
	c, err := d.DialContext(ctx, "tcp", net.JoinHostPort(relay, port))
	if err != nil {
		return err
	}
	defer c.Close()
	if deadline, ok := ctx.Deadline(); ok {
		_ = c.SetDeadline(deadline)
	}
	if l.https {
		tc := tls.Client(c, &tls.Config{RootCAs: roots, ServerName: originName, MinVersion: tls.VersionTLS12})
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

// once runs l's connections at once and returns how long they took: from
// the first connection's start to the last body's last byte.
func once(relay string, roots *x509.CertPool, l load, path string) (time.Duration, error) {
	ctx, cancel := context.WithTimeout(context.Background(), transferLimit)
	defer cancel()
	errs := make(chan error, l.conns)
	start := time.Now()
	for range l.conns {
		go func() { errs <- fetch(ctx, relay, roots, l, path) }()
	}
	var first error
	for range l.conns {
		if err := <-errs; err != nil && first == nil {
			first = err
		}
	}
	return time.Since(start), first
}

// exit ends the build, as its executor does.
func exit(relay string) error {
	c, err := net.DialTimeout("tcp", net.JoinHostPort(relay, "80"), 10*time.Second)
	if err != nil {
		return err
	}
	defer c.Close()
	_ = c.SetDeadline(time.Now().Add(30 * time.Second))
	if _, err := io.WriteString(c, "POST /exit?code=0 HTTP/1.1\r\nHost: artifacts\r\nConnection: close\r\n\r\n"); err != nil {
		return err
	}
	resp, err := http.ReadResponse(bufio.NewReader(c), nil)
	if err != nil {
		return err
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return fmt.Errorf("/exit: answered %d, want 200", resp.StatusCode)
	}
	return nil
}

// guest runs every case and prints a line for each run and each case. The
// lines are the console's, which the host keeps as the evidence.
func guest(args []string) error {
	fset := flag.NewFlagSet("guest", flag.ContinueOnError)
	relay := fset.String("relay", "10.100.0.1", "the relay's address on the build link")
	if err := fset.Parse(args); err != nil {
		return err
	}
	roots, err := fetchCA(*relay)
	if err != nil {
		return err
	}
	fmt.Println("bench: the relay's CA read from its control plane")
	for i, l := range cases {
		var res []float64
		for run := range runs + 1 {
			took, err := once(*relay, roots, l, path(i, run, l))
			if err != nil {
				return fmt.Errorf("%s, run %d: %w", l.name, run, err)
			}
			kind := "timed"
			if run == 0 {
				kind = "warm-up"
			} else {
				res = append(res, l.value(took))
			}
			fmt.Printf("bench: run | %s | %d | %s | %.3f s | %.1f %s\n", l.name, run, kind, took.Seconds(), l.value(took), l.unit())
		}
		sort.Float64s(res)
		fmt.Printf("bench: case | %s | median %.1f | lowest %.1f | highest %.1f | %s\n",
			l.name, res[len(res)/2], res[0], res[len(res)-1], l.unit())
	}
	if err := exit(*relay); err != nil {
		return err
	}
	fmt.Println("bench: the build completed (/exit answered 200)")
	return nil
}
