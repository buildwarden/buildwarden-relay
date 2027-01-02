// Command parity drives one scenario into the Go relay and into the Rust
// relay, each started by the conformance harness from its target file, and
// compares what each recorded (the relay's M2 design, Tests, UC4).
//
//	parity -go <target> -rust <target> -schemas <dir>
//
// Each relay is claimed in vm mode with capture_mode all, the harness's
// resolver, the harness's origin CA as its only upstream root and a typed
// environment, and the build then sends the scenario's exchanges, some of
// them at once, and completes with /exit. Every record's metadata is
// validated against the schema its header names, from the schema files
// under -schemas (copied from the modules conformance/ledger/go.mod pins),
// and the two ledgers are compared on what is material to what is
// produced, as compare.go says. It runs as root: the harness makes network
// namespaces.
package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/signal"
	"strings"

	"github.com/buildwarden/buildwarden-specs/conformance"
	"github.com/buildwarden/buildwarden-specs/conformance/launch"
	"github.com/buildwarden/buildwarden-specs/conformance/runner"
	"github.com/buildwarden/buildwarden-specs/conformance/target"
)

func main() {
	os.Exit(run(os.Args[1:], os.Stdout, os.Stderr))
}

func run(args []string, stdout, stderr io.Writer) int {
	fset := flag.NewFlagSet("parity", flag.ContinueOnError)
	fset.SetOutput(stderr)
	goTarget := fset.String("go", "", "the Go relay's target file")
	rustTarget := fset.String("rust", "", "the Rust relay's target file")
	schemaDir := fset.String("schemas", "", "the directory of the metadata schemas, copied from the modules conformance/ledger/go.mod pins")
	if err := fset.Parse(args); err != nil || fset.NArg() > 0 || *goTarget == "" || *rustTarget == "" || *schemaDir == "" {
		fmt.Fprintln(stderr, "usage: parity -go <target> -rust <target> -schemas <dir>")
		return 2
	}
	if os.Geteuid() != 0 {
		fmt.Fprintln(stderr, "parity: run it as root: the harness makes network namespaces and binds the relay's low ports")
		return 2
	}
	schemas, err := loadSchemas(*schemaDir)
	if err != nil {
		fmt.Fprintf(stderr, "parity: %v\n", err)
		return 1
	}
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt)
	defer stop()

	relays := []struct{ name, target string }{{"the Go relay", *goTarget}, {"the Rust relay", *rustTarget}}
	var sums [2]summary
	var problems []string
	for i, r := range relays {
		out, err := drive(ctx, r.target)
		if err != nil {
			fmt.Fprintf(stderr, "parity: %s (%s): %v\n", r.name, r.target, err)
			return 1
		}
		// A schema failure of the Go relay is a defect of the Go relay,
		// and is reported as one: it does not excuse the Rust relay's.
		for _, p := range checkSchemas(out, schemas) {
			problems = append(problems, fmt.Sprintf("%s: %s", r.name, p))
		}
		sums[i] = summarize(out)
		fmt.Fprintf(stdout, "%s: %d records in %d channels, exit code %d\n", r.name, len(out.ledger.Records), len(sums[i].channels), out.completion.ExitCode)
	}
	problems = append(problems, compare(sums[0], sums[1])...)
	if len(problems) > 0 {
		fmt.Fprintf(stdout, "parity: %d problems:\n", len(problems))
		for _, p := range problems {
			fmt.Fprintf(stdout, "  %s\n", p)
		}
		return 1
	}
	fmt.Fprintln(stdout, "parity: every record's metadata validates, and the two ledgers agree on what is compared")
	return 0
}

// drive starts the relay that the target file at path describes, runs the
// scenario against it, and returns what it recorded.
func drive(ctx context.Context, path string) (*outcome, error) {
	tf, err := target.Read(path)
	if err != nil {
		return nil, err
	}
	if tf.Role != "relay" {
		return nil, fmt.Errorf("its role is %q, not relay", tf.Role)
	}
	h, err := conformance.Version()
	if err != nil {
		return nil, err
	}
	a, err := launch.Attach(tf)
	if err != nil {
		return nil, err
	}
	var out outcome
	c := runner.Case{
		Name: "the parity scenario",
		Role: "relay",
		Ends: true,
		Run:  func(t *runner.T) { scenario(t, &out) },
	}
	rep := runner.Runner{Spec: "parity", Version: "none", Harness: h}.Run(ctx, path, a, []runner.Case{c})
	if rep.Failed() {
		var b strings.Builder
		_ = rep.Write(&b)
		return nil, errors.New("the scenario failed:\n" + b.String())
	}
	if out.ledger == nil {
		return nil, errors.New("the scenario recorded no ledger")
	}
	return &out, nil
}
