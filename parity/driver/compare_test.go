package main

import (
	"strings"
	"testing"

	"github.com/buildwarden/buildwarden-specs/conformance/ledger"
)

func TestABlockIsComparedWithoutItsVersionDateOrConnection(t *testing.T) {
	a := block([]byte("HTTP/1.0 200 OK\r\nDate: x\r\nContent-Length: 3\r\nConnection: close\r\n\r\n"))
	b := block([]byte("HTTP/1.1 200 OK\r\ncontent-length:  3\r\n\r\n"))
	if a != b || a != "status 200 | content-length=3" {
		t.Errorf("%q and %q", a, b)
	}
	if got := block([]byte("HTTP/1.1 502 Bad Gateway\r\n\r\n")); got != "" {
		t.Errorf("the relay's own 502 is compared: %q", got)
	}
	if got := block([]byte("GET /x HTTP/1.1\r\nHost: h\r\n\r\n")); got != "GET /x HTTP/1.1 | host=h" {
		t.Errorf("a request's block: %q", got)
	}
}

func TestAChannelThatDiffersIsReported(t *testing.T) {
	open := ledger.Record{Type: ledger.Open, Schema: ledger.SchemaHTTPOpen,
		Metadata: map[string]any{"method": "GET", "url": "http://o/", "protocol": "HTTP/1.1"}}
	body := func(status int64, hash byte) ledger.Record {
		return ledger.Record{Type: ledger.Close, Schema: ledger.SchemaHTTPBody, PayloadSize: 4,
			HashBlock: []byte{hash}, Metadata: map[string]any{"status": status}}
	}
	same := describe(open, []ledger.Record{body(200, 1)}, true)
	if same != describe(open, []ledger.Record{body(200, 1)}, true) {
		t.Fatal("one channel described twice differs")
	}
	for _, other := range []string{
		describe(open, []ledger.Record{body(200, 2)}, true),
		describe(open, []ledger.Record{body(404, 1)}, true),
		describe(open, []ledger.Record{body(200, 1)}, false),
	} {
		problems := compare(summary{channels: []string{same}}, summary{channels: []string{other}})
		if len(problems) != 2 {
			t.Errorf("%q against %q: %q", same, other, problems)
		}
	}
	if p := compare(summary{exit: 0}, summary{exit: 1}); len(p) != 1 || !strings.Contains(p[0], "exit code") {
		t.Errorf("the exit codes: %q", p)
	}
}

func TestAValueJSONCannotHoldFails(t *testing.T) {
	if _, err := jsonValue(map[string]any{"a": []any{int64(1), "x", nil, true}}); err != nil {
		t.Error(err)
	}
	if _, err := jsonValue(map[string]any{"a": []byte{1}}); err == nil {
		t.Error("a byte string passes")
	}
}
