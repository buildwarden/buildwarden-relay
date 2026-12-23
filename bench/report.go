package main

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"runtime"
	"slices"
	"strings"
)

// row is one form's results, in the order of cases.
type row struct {
	form    form
	results []result
}

// cell is the median of r, with its lowest and highest in brackets.
func cell(r result) string {
	s := slices.Sorted(slices.Values(r))
	return fmt.Sprintf("%.0f (%.0f to %.0f)", s[len(s)/2], s[0], s[len(s)-1])
}

// table is one group's rows as Markdown.
func table(name string, rows []row) string {
	var b strings.Builder
	fmt.Fprintf(&b, "\nBuild side: %s\n\n| Form | CPUs |", name)
	for _, l := range cases {
		unit := "MiB/s"
		if l.rate {
			unit = "requests/s"
		}
		fmt.Fprintf(&b, " %s, %s |", l.name, unit)
	}
	b.WriteString("\n|---|---|" + strings.Repeat("---|", len(cases)) + "\n")
	for _, r := range rows {
		cpus := runtime.NumCPU()
		if r.form.vm {
			cpus = 1
		}
		fmt.Fprintf(&b, "| %s | %d |", r.form.name, cpus)
		for _, res := range r.results {
			fmt.Fprintf(&b, " %s |", cell(res))
		}
		b.WriteString("\n")
	}
	return b.String()
}

// field is the first value of the line key names in a file of
// "key : value" lines, such as /proc/cpuinfo.
func field(text, key string) string {
	for line := range strings.Lines(text) {
		k, v, ok := strings.Cut(line, ":")
		if ok && strings.TrimSpace(k) == key {
			return strings.TrimSpace(v)
		}
	}
	return "unknown"
}

// read is the file at path without the space around it, or "unknown": a
// machine need not say what it is.
func read(path string) string {
	b, err := os.ReadFile(path)
	if s := strings.TrimSpace(string(b)); err == nil && s != "" {
		return s
	}
	return "unknown"
}

// header is what the table's numbers depend on: the machine, and built, the
// lines `cargo xtask bench build` wrote of what it built.
func header(ctx context.Context, built string) (string, error) {
	out, err := exec.CommandContext(ctx, "qemu-system-x86_64", "--version").Output()
	if err != nil {
		return "", fmt.Errorf("qemu-system-x86_64 --version: %w", err)
	}
	qemu, _, _ := strings.Cut(string(out), "\n")
	var b strings.Builder
	b.WriteString("Throughput of the relay's forms: the median of five runs (lowest to highest)\n\n")
	fmt.Fprintf(&b, "- machine: %s %s\n", read("/sys/class/dmi/id/sys_vendor"), read("/sys/class/dmi/id/product_name"))
	fmt.Fprintf(&b, "- CPU: %s, %d CPUs\n", field(read("/proc/cpuinfo"), "model name"), runtime.NumCPU())
	fmt.Fprintf(&b, "- kernel: %s\n", read("/proc/sys/kernel/osrelease"))
	fmt.Fprintf(&b, "- qemu: %s\n", qemu)
	for line := range strings.Lines(strings.TrimSpace(built)) {
		fmt.Fprintf(&b, "- %s\n", strings.TrimSpace(line))
	}
	return b.String(), nil
}
