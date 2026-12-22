// Command bench times one workload through each form of the relay and prints
// a table of the forms' throughput (bench/README.md).
//
//	bench -versions <file> -out <directory>
//
// It runs from the repository's root, as root, with /dev/kvm. Each form is
// started by the conformance harness from a target file and claimed with
// capture_mode none. No number passes or fails anything: the command fails
// when a form does not start, a transfer errs, or a form's ledger does not
// hold every byte of one.
package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"time"

	"github.com/buildwarden/buildwarden-specs/conformance"
	"github.com/buildwarden/buildwarden-specs/conformance/launch"
	"github.com/buildwarden/buildwarden-specs/conformance/runner"
	"github.com/buildwarden/buildwarden-specs/conformance/target"
)

// form is one row of the table: a form of the relay on one build link.
type form struct {
	name, target string
	// vm says that the form is a VM, which has one CPU; any other form is a
	// process, which has all of the host's.
	vm bool
}

// group is the rows whose build side runs on one network stack. A number is
// comparable within its group only; the unikernel is in both.
type group struct {
	name  string
	forms []form
}

var groups = []group{
	{"Linux's stack (`ip`)", []form{
		{"unikernel", "conformance/targets/relay-unikernel-x86_64.toml", true},
		{"appliance", "conformance/targets/relay-appliance-x86_64.toml", true},
		{"Rust relay, vm mode", "parity/targets/rust-vm.toml", false},
		{"Go relay, vm mode", "parity/targets/go-vm.toml", false},
	}},
	{"The harness's stack (`frames`)", []form{
		{"unikernel", "conformance/targets/relay-unikernel-x86_64-frames.toml", true},
		{"Rust relay, host mode", "parity/targets/rust-host.toml", false},
		{"Go relay, host mode", "parity/targets/go-host.toml", false},
	}},
}

// limit bounds one form's whole run: 24 transfers of up to 256 MiB.
const limit = 30 * time.Minute

func main() {
	os.Exit(run(os.Args[1:], os.Stdout, os.Stderr))
}

func run(args []string, stdout, stderr io.Writer) int {
	fset := flag.NewFlagSet("bench", flag.ContinueOnError)
	fset.SetOutput(stderr)
	versions := fset.String("versions", "", "the file of what `cargo xtask bench build` built, a line for each")
	out := fset.String("out", "", "the directory the table is written to")
	if err := fset.Parse(args); err != nil || fset.NArg() > 0 || *versions == "" || *out == "" {
		fmt.Fprintln(stderr, "usage: bench -versions <file> -out <directory>")
		return 2
	}
	if os.Geteuid() != 0 {
		fmt.Fprintln(stderr, "bench: run it as root: the harness makes network namespaces and binds the relay's low ports")
		return 2
	}
	// The harness would fall back to emulation, whose numbers say nothing.
	if err := kvm("/dev/kvm"); err != nil {
		fmt.Fprintf(stderr, "bench: %v: the VMs are timed under KVM only\n", err)
		return 1
	}
	built, err := os.ReadFile(*versions)
	if err != nil {
		fmt.Fprintf(stderr, "bench: %v: run `cargo xtask bench build` first\n", err)
		return 1
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt)
	defer stop()
	head, err := header(ctx, string(built))
	if err != nil {
		fmt.Fprintf(stderr, "bench: %v\n", err)
		return 1
	}

	var b strings.Builder
	b.WriteString(head)
	for _, g := range groups {
		rows := make([]row, 0, len(g.forms))
		for _, f := range g.forms {
			fmt.Fprintf(stderr, "bench: %s, %s\n", g.name, f.name)
			results, err := drive(ctx, f.target)
			if err != nil {
				fmt.Fprintf(stderr, "bench: %s (%s): %v\n", f.name, f.target, err)
				return 1
			}
			rows = append(rows, row{f, results})
		}
		b.WriteString(table(g.name, rows))
	}
	fmt.Fprint(stdout, b.String())
	path := filepath.Join(*out, "throughput-"+time.Now().UTC().Format("20060102T150405Z")+".md")
	if err := os.WriteFile(path, []byte(b.String()), 0o644); err != nil {
		fmt.Fprintf(stderr, "bench: %v\n", err)
		return 1
	}
	fmt.Fprintf(stderr, "bench: wrote %s\n", path)
	return 0
}

// kvm is an error unless the device at path opens for reading and writing,
// as qemu opens it.
func kvm(path string) error {
	f, err := os.OpenFile(path, os.O_RDWR, 0)
	if err != nil {
		return err
	}
	return f.Close()
}

// drive starts the relay that the target file at path describes, runs every
// case through it, and returns each case's results in the order of cases.
func drive(ctx context.Context, path string) ([]result, error) {
	tf, err := target.Read(path)
	if err != nil {
		return nil, err
	}
	h, err := conformance.Version()
	if err != nil {
		return nil, err
	}
	a, err := launch.Attach(tf)
	if err != nil {
		return nil, err
	}
	var results []result
	c := runner.Case{
		Name: "the throughput workload",
		Role: "relay",
		Ends: true,
		Run:  func(t *runner.T) { results = workload(t) },
	}
	rep := runner.Runner{Spec: "bench", Version: "none", Harness: h, Limit: limit}.Run(ctx, path, a, []runner.Case{c})
	if rep.Failed() {
		var b strings.Builder
		_ = rep.Write(&b)
		return nil, errors.New("the workload failed:\n" + b.String())
	}
	if len(results) != len(cases) {
		return nil, errors.New("the workload did not run to its end")
	}
	return results, nil
}
