package main

import (
	"fmt"
	"os"
	"strconv"
	"time"
)

const mib = 1 << 20

// load is one case of the workload, as bench/workload.go has it: conns
// connections at once, each sending requests requests, one after another,
// for a body of size bytes.
type load struct {
	name                  string
	https                 bool
	conns, requests, size int
	// rate says that the case is told in requests per second.
	rate bool
}

// cases are bench/README.md's four.
var cases = []load{
	{name: "HTTP", conns: 1, requests: 1, size: 256 * mib},
	{name: "HTTPS", https: true, conns: 1, requests: 1, size: 256 * mib},
	{name: "HTTPS x 8", https: true, conns: 8, requests: 1, size: 32 * mib},
	{name: "Small", https: true, conns: 1, requests: 1000, size: 1024, rate: true},
}

// runs is how often a case is timed, after one run that is not.
const runs = 5

const originName = "origin.example"

func (l load) bytes() int64 { return int64(l.conns) * int64(l.requests) * int64(l.size) }

func (l load) value(d time.Duration) float64 {
	if l.rate {
		return float64(l.conns*l.requests) / d.Seconds()
	}
	return float64(l.bytes()) / mib / d.Seconds()
}

func (l load) unit() string {
	if l.rate {
		return "req/s"
	}
	return "MiB/s"
}

// path is what run of case i asks the origin for.
func path(i, run int, l load) string {
	return fmt.Sprintf("/case-%d/run-%d/%d", i, run, l.size)
}

// VZBENCH_SHRINK divides the three large bodies, for a rehearsal of the
// flow under emulation. No reported number is from a shrunken run: the
// guest and the host both say when it is set.
func init() {
	n, err := strconv.Atoi(os.Getenv("VZBENCH_SHRINK"))
	if err != nil || n <= 1 {
		return
	}
	fmt.Printf("bench: REHEARSAL: bodies shrunk %d times; these are not measurements\n", n)
	for i := range cases {
		if cases[i].size >= mib {
			cases[i].size /= n
		}
	}
}
