package main

import (
	"bufio"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"strings"
	"syscall"
	"time"
)

// outcome words a dial's result as the vznet report does.
func outcome(err error) string {
	var ne net.Error
	switch {
	case err == nil:
		return "connected"
	case errors.Is(err, syscall.ECONNREFUSED):
		return "refused"
	case errors.Is(err, syscall.ENETUNREACH), errors.Is(err, syscall.EHOSTUNREACH):
		return "unreachable"
	case errors.As(err, &ne) && ne.Timeout():
		return "timeout"
	}
	return err.Error()
}

// get sends one HTTP/1.1 request for / on c with the Host header host, and
// returns the status line and the body's first line.
func get(c net.Conn, host string) string {
	_ = c.SetDeadline(time.Now().Add(15 * time.Second))
	if _, err := io.WriteString(c, "GET /probe HTTP/1.1\r\nHost: "+host+"\r\nConnection: close\r\n\r\n"); err != nil {
		return "write: " + err.Error()
	}
	br := bufio.NewReader(c)
	status, err := br.ReadString('\n')
	if err != nil {
		return "no reply: " + outcome(err)
	}
	body := ""
	for {
		line, err := br.ReadString('\n')
		if err != nil {
			break
		}
		if strings.TrimSpace(line) == "" {
			b, _ := br.ReadString('\n')
			body = strings.TrimSpace(b)
			break
		}
	}
	if len(body) > 100 {
		body = body[:100]
	}
	return strings.TrimSpace(status) + " | " + body
}

// probe says what the build link reaches: each target dialed directly, and
// asked for through the relay's proxy by its address as the Host.
//
// A target is name=address:port.
func probe(args []string) error {
	fset := flag.NewFlagSet("probe", flag.ContinueOnError)
	relay := fset.String("relay", "10.100.0.1", "the relay's address on the build link")
	if err := fset.Parse(args); err != nil {
		return err
	}
	for _, t := range fset.Args() {
		name, addr, ok := strings.Cut(t, "=")
		if !ok {
			return fmt.Errorf("target %q is not name=address:port", t)
		}
		// Directly: a TCP connection to the address itself.
		c, err := net.DialTimeout("tcp4", addr, 4*time.Second)
		line := outcome(err)
		if err == nil {
			line += "; GET: " + get(c, addr)
			_ = c.Close()
		}
		fmt.Printf("probe: direct | %s | %s | %s\n", name, addr, line)
		// Through the proxy: a request to the relay's port 80, for the
		// address as its Host.
		c, err = net.DialTimeout("tcp4", net.JoinHostPort(*relay, "80"), 4*time.Second)
		line = outcome(err)
		if err == nil {
			line = get(c, addr)
			_ = c.Close()
		}
		fmt.Printf("probe: proxied | %s | Host: %s | %s\n", name, addr, line)
	}
	// DNS to an address that is not the relay's: the firewall redirects it.
	for _, server := range []string{*relay, "192.168.64.1", "1.1.1.1"} {
		r := &net.Resolver{PreferGo: true, Dial: func(ctx context_, network, _ string) (net.Conn, error) {
			var d net.Dialer
			return d.DialContext(ctx, network, net.JoinHostPort(server, "53"))
		}}
		ctx, cancel := timeout(4 * time.Second)
		addrs, err := r.LookupHost(ctx, originName)
		cancel()
		fmt.Printf("probe: dns | %s | %s -> %v %s\n", server, originName, addrs, errText(err))
	}
	_ = os.Stdout.Sync()
	return nil
}
