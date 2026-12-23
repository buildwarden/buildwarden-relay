// Command vzbench is the two ends of the spike's measurements
// (spike/vzlinux/REPORT.md).
//
//	vzbench host   on the Mac: the origin, the resolver, the collector and
//	               the claimant of bench/, around a relay the runner started
//	vzbench guest  in the Linux build guest: bench/'s workload, timed there
//	vzbench probe  in the Linux build guest: what the build link reaches
//
// The workload is bench/workload.go's, cut in two: the harness there is the
// build environment too, and here the build environment is a VM.
package main

import (
	"fmt"
	"os"
)

func main() {
	if len(os.Args) < 2 {
		fmt.Fprintln(os.Stderr, "usage: vzbench host|guest|probe [flags]")
		os.Exit(2)
	}
	var err error
	switch os.Args[1] {
	case "host":
		err = host(os.Args[2:])
	case "guest":
		err = guest(os.Args[2:])
	case "probe":
		err = probe(os.Args[2:])
	default:
		err = fmt.Errorf("unknown command %q", os.Args[1])
	}
	if err != nil {
		fmt.Fprintf(os.Stderr, "vzbench: %v\n", err)
		os.Exit(1)
	}
}
