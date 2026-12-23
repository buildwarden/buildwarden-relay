package main

import (
	"net/http/httptest"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/buildwarden/buildwarden-specs/conformance/ledger"
	"github.com/buildwarden/buildwarden-specs/conformance/target"
)

func TestCellIsTheMedianAndTheSpread(t *testing.T) {
	if got := cell(result{30, 10, 50, 20, 40}); got != "30 (10 to 50)" {
		t.Errorf("cell: %q", got)
	}
}

func TestACasesFigure(t *testing.T) {
	// 8 connections of 32 MiB in 2 s are 128 MiB/s; 1,000 requests in 2 s
	// are 500 a second, whatever their size.
	if got := cases[2].value(2 * time.Second); got != 128 {
		t.Errorf("HTTPS x 8: %v MiB/s, want 128", got)
	}
	if got := cases[3].value(2 * time.Second); got != 500 {
		t.Errorf("Small: %v requests/s, want 500", got)
	}
}

func TestATableRowNamesAVMsOneCPU(t *testing.T) {
	r := make([]result, len(cases))
	for i := range r {
		r[i] = result{1, 2, 3, 4, 5}
	}
	got := table("a stack", []row{{form{"unikernel", "", true}, r}})
	if !strings.Contains(got, "| unikernel | 1 | 3 (1 to 5) |") {
		t.Errorf("the table:\n%s", got)
	}
}

func TestTheOriginAnswersTheSizeAsked(t *testing.T) {
	for _, l := range cases {
		w := httptest.NewRecorder()
		origin(w, httptest.NewRequest("GET", "/case/"+strconv.Itoa(l.size), nil))
		if w.Code != 200 || w.Body.Len() != l.size {
			t.Errorf("%s: %d with %d bytes, want %d", l.name, w.Code, w.Body.Len(), l.size)
		}
	}
	w := httptest.NewRecorder()
	origin(w, httptest.NewRequest("GET", "/case/none", nil))
	if w.Code != 400 {
		t.Errorf("a path with no size: %d, want 400", w.Code)
	}
}

// recorded counts the bodies into the build of one path's exchanges, and
// neither another path's nor what the build sent.
func TestRecordedCountsOnePathsResponses(t *testing.T) {
	open := func(i int, url string) ledger.Record {
		return ledger.Record{Index: i, Channel: i, Type: ledger.Open, Metadata: map[string]any{"url": url}}
	}
	body := func(i, ch int, size int64) ledger.Record {
		return ledger.Record{Index: i, Channel: ch, Schema: ledger.SchemaHTTPBody, PayloadSize: size}
	}
	l := &ledger.Ledger{Records: []ledger.Record{
		open(0, "http://origin.example/case-0/run-1/5"), body(1, 0, 3), body(2, 0, 2), body(3, 0, -7),
		open(4, "http://origin.example/case-0/run-2/5"), body(5, 4, 5),
	}}
	if got := recorded(l, "/case-0/run-1/5"); got != 5 {
		t.Errorf("recorded %d bytes, want 5", got)
	}
}

func TestEveryRowsTargetIsARelays(t *testing.T) {
	for _, g := range groups {
		for _, f := range g.forms {
			tf, err := target.Read(filepath.Join("..", f.target))
			if err != nil {
				t.Errorf("%s: %v", f.name, err)
				continue
			}
			if frames := tf.Relay.Link == "frames"; tf.Role != "relay" || frames != strings.Contains(g.name, "frames") {
				t.Errorf("%s: role %q on a %q link, in the group %s", f.target, tf.Role, tf.Relay.Link, g.name)
			}
		}
	}
}

func TestWithoutKVMNothingRuns(t *testing.T) {
	if err := kvm(filepath.Join(t.TempDir(), "kvm")); err == nil {
		t.Error("no device, and no error")
	}
}
